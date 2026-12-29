//! Contract tests (README.md "How it is tested"): the pass driven through recording fakes of bd, git, the
//! lib.sh seam, the harness programs, liveness and the clock. Push mode's merge-and-push is
//! also run once against real temporary repositories.

use crate::halt::{self, HaltArgs, HaltCtx, HaltPorts};
use crate::model::*;
use crate::pass::Pass;
use crate::ports::*;
use crate::pr::{PrPass, PrTools};
use crate::records::{Against, Files, Graphs, Question};
use crate::report::Reporter;
use crate::testutil::tmpdir;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

// ──────────────────────────────────────────────────────────────────────────────
// Fakes
// ──────────────────────────────────────────────────────────────────────────────

/// The fixtures still name a bead the way bd did; the pass reads the lifecycle state
/// (sp-mve9i), so each word is the machine's equivalent: done -> SUBMITTED, open -> READY,
/// in progress -> WORKING. Anything else is already a lifecycle state.
fn lc_word(bd_word: &str) -> String {
    match bd_word {
        "closed" => "SUBMITTED",
        "open" => "READY",
        "in_progress" => "WORKING",
        other => other,
    }
    .to_string()
}

#[derive(Default)]
struct FakeBeads {
    rows: std::rc::Rc<RefCell<HashMap<String, BeadRow>>>,
    /// Lifecycle state seen by a re-read (`bead_lc_state`), when it differs from the scan.
    reread: std::rc::Rc<RefCell<HashMap<String, String>>>,
    fail: Cell<bool>,
    batched: RefCell<HashSet<String>>,
}

impl Beads for FakeBeads {
    fn show(&self, ids: &[String]) -> Result<Vec<BeadRow>, String> {
        if self.fail.get() {
            return Err("unreachable".into());
        }
        let r = self.rows.borrow();
        Ok(ids.iter().filter_map(|i| r.get(i).cloned()).collect())
    }
    fn bead_lc_state(&self, id: &str) -> String {
        if let Some(s) = self.reread.borrow().get(id) {
            return lc_word(s);
        }
        self.rows
            .borrow()
            .get(id)
            .map(|b| b.state.clone())
            .unwrap_or_else(|| "-".into())
    }
    fn in_round(&self, id: &str) -> bool {
        self.batched.borrow().contains(id)
    }
    fn context(&self, id: &str, _now: i64) -> String {
        format!("(fixture context for {id})")
    }
}

#[derive(Default)]
struct FakeGit {
    /// `merged_tree` by tip; a tip not listed does not merge.
    merged_trees: RefCell<HashMap<String, String>>,
    /// Files every revision holds, by path.
    files: RefCell<HashMap<String, String>>,
    conflicting: RefCell<HashSet<String>>,
    /// branch → tip
    refs: RefCell<Vec<(String, String)>>,
    content: RefCell<HashSet<String>>,
    ancestors: RefCell<HashSet<(String, String)>>,
    shas: RefCell<HashMap<String, String>>,
    /// What the next fetch brings in.
    arrives: RefCell<Option<(String, String)>>,
    /// A ref's next answers, popped from the end.
    successive: RefCell<std::collections::BTreeMap<String, Vec<String>>>,
    head: Cell<u32>,
    tree: Cell<bool>,
    /// The base commit the landing tree was last checked out at.
    landing_at: RefCell<Option<Option<String>>>,
    merge_conflict: RefCell<HashSet<String>>,
    deleted: RefCell<Vec<String>>,
    matching: RefCell<HashMap<String, Vec<String>>>,
    /// branch → the subjects of its commits ahead of the base
    subjects: RefCell<HashMap<String, String>>,
    /// grep → `sha\tsubject` lines on the base
    grep: RefCell<HashMap<String, String>>,
    /// Every per-branch call, as `method args`, in the order made.
    calls: RefCell<Vec<String>>,
    unanswered: Cell<u64>,
    /// The branches `merged_spira_refs` answers for.
    merged: RefCell<HashSet<String>>,
    /// tip → the paths `changed_paths` answers; a tip not listed is unanswerable.
    changed: RefCell<HashMap<String, Vec<String>>>,
    /// (from, to) → the paths between two commits, asked before `changed`.
    between: RefCell<HashMap<(String, String), Vec<String>>>,
    /// What `merge_base` answers; None is a merge base git could not give.
    fork: RefCell<Option<String>>,
}

impl FakeGit {
    fn rec(&self, s: String) {
        self.calls.borrow_mut().push(s);
    }
    fn called(&self, method: &str, subject: &str) -> bool {
        self.calls
            .borrow()
            .iter()
            .any(|c| c.starts_with(method) && c.contains(subject))
    }
    fn add(&self, br: &str, tip: &str) {
        self.refs.borrow_mut().push((br.into(), tip.into()));
    }
}

impl Git for FakeGit {
    fn spira_refs(&self, _: &Path) -> Vec<(String, String)> {
        self.refs.borrow().clone()
    }
    fn merged_spira_refs(&self, _: &Path, base: &str) -> HashSet<String> {
        self.rec(format!("merged_spira_refs {base}"));
        self.merged.borrow().clone()
    }
    fn branch_exists(&self, _: &Path, b: &str) -> bool {
        self.rec(format!("branch_exists {b}"));
        self.refs.borrow().iter().any(|(x, _)| x == b)
    }
    fn rev_parse(&self, _: &Path, rev: &str) -> Option<String> {
        self.rec(format!("rev_parse {rev}"));
        if let Some(next) = self.successive.borrow_mut().get_mut(rev) {
            return next.pop();
        }
        if let Some((_, t)) = self.refs.borrow().iter().find(|(b, _)| b == rev) {
            return Some(t.clone());
        }
        let r = rev.trim_end_matches("^{commit}");
        self.shas.borrow().get(r).cloned()
    }
    fn is_ancestor(&self, _: &Path, a: &str, b: &str) -> bool {
        self.rec(format!("is_ancestor {a} {b}"));
        self.ancestors
            .borrow()
            .contains(&(a.to_string(), b.to_string()))
    }
    fn conflicts(&self, _: &Path, _: &str, tip: &str) -> bool {
        self.conflicting.borrow().contains(tip)
    }
    fn content_on_base(&self, _: &Path, b: &str, _: &str) -> bool {
        self.rec(format!("content_on_base {b}"));
        self.content.borrow().contains(b)
    }
    fn count(&self, _: &Path, range: &str) -> Option<u64> {
        self.rec(format!("count {range}"));
        Some(2)
    }
    fn unanswered(&self) -> u64 {
        self.unanswered.get()
    }
    fn fetch(&self, _: &Path, remote: &str) {
        self.rec(format!("fetch {remote}"));
        if let Some((refname, sha)) = self.arrives.borrow().clone() {
            self.shas.borrow_mut().insert(refname, sha);
        }
    }
    fn tree_ok(&self, _: &Path) -> bool {
        self.tree.get()
    }
    fn tree_add_detached(&self, _: &Path, _: &Path, _: &str) {
        self.tree.set(true);
    }
    fn tree_on_landing(&self, _: &Path, base: &str) -> bool {
        *self.landing_at.borrow() == Some(self.shas.borrow().get(base).cloned())
    }
    fn tree_checkout_landing(&self, _: &Path, base: &str) -> bool {
        self.rec(format!("tree_checkout_landing {base}"));
        *self.landing_at.borrow_mut() = Some(self.shas.borrow().get(base).cloned());
        true
    }
    fn tree_merge(&self, _: &Path, _: &str, b: &str, _: &str, _: &str) -> Result<(), String> {
        self.rec(format!("tree_merge {b}"));
        let conflicting = self.merge_conflict.borrow();
        if self
            .refs
            .borrow()
            .iter()
            .any(|(br, tip)| tip == b && conflicting.contains(br))
            || conflicting.contains(b)
        {
            return Err("f.txt".into());
        }
        self.head.set(self.head.get() + 1);
        Ok(())
    }
    fn tree_head(&self, _: &Path) -> Option<String> {
        Some(format!("head{}", self.head.get()))
    }
    fn tree_reset_hard(&self, _: &Path, _: &str) {}
    fn tree_merge_abort(&self, _: &Path) {}
    fn delete_branch(&self, _: &Path, b: &str) -> bool {
        self.deleted.borrow_mut().push(b.into());
        true
    }
    fn refs_matching(&self, _: &Path, p: &str) -> Vec<String> {
        self.matching.borrow().get(p).cloned().unwrap_or_default()
    }
    fn log_grep(&self, _: &Path, g: &str, _: &[String]) -> Option<String> {
        self.grep.borrow().get(g).cloned()
    }
    fn merged_tree(&self, _: &Path, _: &str, tip: &str) -> Option<String> {
        self.merged_trees.borrow().get(tip).cloned()
    }
    fn merge_base(&self, _: &Path, _: &str, _: &str) -> Option<String> {
        self.fork.borrow().clone()
    }
    fn read_at(&self, _: &Path, _: &str, path: &str) -> Result<Option<String>, String> {
        if let Some(text) = self.files.borrow().get(path) {
            return Ok(Some(text.clone()));
        }
        Ok((path == spira_config::BRIEF_PATH)
            .then(|| "## Surfaces\n- Cards: served by `web/cards.rs`\n".to_string()))
    }
    fn changed_paths(&self, _: &Path, from: &str, to: &str) -> Option<Vec<String>> {
        self.rec(format!("changed_paths {to}"));
        if let Some(p) = self
            .between
            .borrow()
            .get(&(from.to_string(), to.to_string()))
        {
            return Some(p.clone());
        }
        self.changed.borrow().get(to).cloned()
    }
    fn log_subjects(&self, _: &Path, range: &str, _: &[&str]) -> Option<String> {
        let br = range.rsplit("..").next()?;
        self.subjects.borrow().get(br).cloned()
    }
    fn commit_body(&self, _: &Path, _: &str) -> Option<String> {
        None
    }
}

#[derive(Default)]
struct FakeLib {
    content_refused: Cell<Option<i32>>,
    reap_refused: RefCell<Option<String>>,
    calls: RefCell<Vec<String>>,
    rebase_fail: RefCell<HashMap<String, Rebase>>,
    recut: RefCell<Option<Recut>>,
    requeues: Cell<u32>,
    incident_out: RefCell<Option<Result<String, i32>>>,
    push_err: RefCell<Option<String>>,
    close_err: RefCell<Option<String>>,
    cases: RefCell<Vec<PathBuf>>,
    diagnosis_out: RefCell<Option<Result<String, String>>>,
    owned: RefCell<Vec<String>>,
}

impl FakeLib {
    fn rec(&self, s: String) {
        self.calls.borrow_mut().push(s);
    }
    fn has(&self, prefix: &str) -> bool {
        self.calls.borrow().iter().any(|c| c.starts_with(prefix))
    }
    fn count(&self, prefix: &str) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with(prefix))
            .count()
    }
    fn find(&self, prefix: &str) -> String {
        self.calls
            .borrow()
            .iter()
            .find(|c| c.starts_with(prefix))
            .cloned()
            .unwrap_or_default()
    }
}

impl Lib for FakeLib {
    fn gate_owned(&self, _: &str) -> Result<Vec<String>, String> {
        Ok(self.owned.borrow().clone())
    }
    fn reopen(&self, id: &str, cause: &str, note: &str) {
        self.rec(format!("reopen {id} {cause} {note}"));
    }
    fn event(&self, kind: &str, id: &str, title: &str, _: &str) {
        self.rec(format!("event {kind} {id} {title}"));
    }
    fn noverdict(&self, id: &str, _: &str, repo: &str, reason: &str, outcome: &str, _: &str) {
        self.rec(format!("noverdict {id} {repo} {reason} {outcome}"));
    }
    fn file_incident(&self, f: &crate::model::IncidentFiling) -> Result<String, String> {
        self.rec(format!(
            "incident {} {} {} {}\n{}",
            f.cause, f.repo, f.reference, f.title, f.body
        ));
        match self.incident_out.borrow().clone() {
            Some(Err(rc)) => Err(format!("exit {rc}")),
            Some(Ok(printed)) => Ok(printed
                .lines()
                .map(str::trim)
                .next_back()
                .unwrap_or("")
                .to_string()),
            None => Ok("sp-inc1".into()),
        }
    }
    fn start_death_diagnosis(
        &self,
        case: &spira_config::gate_death::Case,
        path: &Path,
    ) -> Result<String, String> {
        self.rec(format!("diagnose {} {}", case.bead, case.tip));
        self.cases.borrow_mut().push(path.to_path_buf());
        self.diagnosis_out
            .borrow()
            .clone()
            .unwrap_or_else(|| Ok("sp-mend1".into()))
    }
    fn ask_retire_reviewer(
        &self,
        bead: &str,
        subject: &str,
        default: &str,
        body: &str,
    ) -> Result<(), String> {
        self.rec(format!(
            "retire-ask [{bead}] {subject} | {default} | {body}"
        ));
        Ok(())
    }
    fn disarm_reviewer(&self) -> Result<(), String> {
        self.rec("disarm".into());
        Ok(())
    }
    fn file_reviewer_removal(&self, subject: &str) -> Result<String, String> {
        self.rec(format!("removal {subject}"));
        Ok("sp-removal".into())
    }
    fn close_incident(&self, id: &str, evidence: &str) -> Result<(), String> {
        self.rec(format!("close_incident {id} {evidence}"));
        match self.close_err.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
    fn ask_rebase_loop(&self, a: &[&str]) {
        self.rec(format!("ask_rebase_loop {}", a.join(" ")));
    }
    fn ask_red_recurring(&self, id: &str, _: &str, _: &str, class: &str, _: &str) {
        self.rec(format!("ask_red_recurring {id} {class}"));
    }
    fn ask_rebase_refused(&self, id: &str, _: &str, _: &str, reason: &str) {
        self.rec(format!("ask_rebase_refused {id} {reason}"));
    }
    fn ask_budget_deferred(&self, br: &str, repo: &str, n: u32) {
        self.rec(format!("ask_budget_deferred {br} {repo} {n}"));
    }
    fn ask_repo_unreadable(&self, repo: &str, path: &Path) {
        self.rec(format!("ask_repo_unreadable {repo} {}", path.display()));
    }
    fn rebase(&self, br: &str, onto: &str, _: &Path, _: &str) -> Rebase {
        self.rec(format!("rebase {br} {onto}"));
        self.rebase_fail
            .borrow()
            .get(br)
            .cloned()
            .unwrap_or(Rebase {
                ok: true,
                ..Default::default()
            })
    }
    fn recut(&self, br: &str, _: &str, _: &Path, _: &str) -> Recut {
        self.rec(format!("recut {br}"));
        self.recut.borrow().clone().unwrap_or_default()
    }
    fn bump_requeue(&self, id: &str, r: &str) {
        self.rec(format!("bump_requeue {id} {r}"));
    }
    fn requeues_of(&self, _: &str) -> u32 {
        self.requeues.get()
    }
    fn conflict_note(&self, a: &[&str]) -> String {
        format!("conflict-note {}", a[1])
    }
    fn other_beads(&self, _: &Path, _: &str, _: &str, _: &str) -> String {
        String::new()
    }
    fn pr_merged(&self, _: &Path, _: &str) -> bool {
        false
    }
    fn note(&self, id: &str, text: &str) {
        self.rec(format!("note {id} {text}"));
    }
    fn push(&self, _: &Path, remote: &str, refspec: &str) -> Result<(), String> {
        self.rec(format!("push {remote} {refspec}"));
        match self.push_err.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
    fn land_subject(&self, id: &str) -> String {
        format!("spira: land {id}")
    }
    fn deliver_delivered(&self, id: &str, sha: &str) {
        self.rec(format!("deliver_delivered {id} {sha}"));
    }
    fn close_on_land(&self, id: &str, sha: &str) {
        self.rec(format!("close_on_land {id} {sha}"));
    }
    fn content_on_base(&self, id: &str, proof: &str) -> bool {
        self.rec(format!("content_on_base {id} {proof}"));
        self.content_refused.get().is_none()
    }
    fn reap_landed(&self, id: &str, branch: &str, _: &Path, why: &str) -> Result<(), String> {
        self.rec(format!("reap_landed {id} {branch} {why}"));
        match self.reap_refused.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
    fn prune_worktrees(&self, _: &Path) {
        self.rec("prune_worktrees".into());
    }
    fn ask_refresh_loop(&self, _: &Path, name: &str, br: &str, id: &str, _: &str, n: u32) {
        self.rec(format!("ask_refresh_loop {id} {br} {name} {n}"));
    }
    fn deliver_pr_merged(&self, _: &Path, id: &str, br: &str, sha: &str) -> bool {
        self.rec(format!("deliver_pr_merged {id} {br} {sha}"));
        true
    }
    fn force_push(&self, _: &Path, remote: &str, br: &str) -> Result<(), String> {
        self.rec(format!("force_push {remote} {br}"));
        match self.push_err.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

#[derive(Default)]
struct FakeTools {
    pressure: RefCell<String>,
    gates: RefCell<HashMap<String, (i32, String)>>,
    gate_calls: RefCell<Vec<(String, String, String)>>,
    confine: RefCell<HashMap<String, (i32, String)>>,
    skews: RefCell<Vec<(PathBuf, Vec<String>)>>,
    /// Advance the fake clock by this much per gate (to exercise the budget).
    gate_cost: Cell<u64>,
    clock: RefCell<Option<std::rc::Rc<FakeClock>>>,
    /// Concurrent gates (D14): started and not yet collected, as (ticket, branch).
    running: RefCell<Vec<(u64, String)>>,
    next_ticket: Cell<u64>,
    /// `start <br>` / `done <br>` in the order they happened.
    trace: RefCell<Vec<String>>,
    max_running: Cell<usize>,
    /// Which running gate finishes next: the first one named here, else the oldest.
    finish_first: RefCell<Vec<String>>,
    slots_free: Cell<Option<usize>>,
    probes: Cell<u32>,
    /// `rebase_stale` calls, and the exit it answers (default 0).
    rebased: RefCell<Vec<String>>,
    rebase_rc: Cell<i32>,
    /// forge (sp-t4y60): `selector -> answer` for `pr-state`; absent means `None`.
    forge_pr_state: RefCell<HashMap<String, String>>,
    forge_pr_create_n: Cell<Option<u64>>,
    forge_pr_list_open: RefCell<Vec<(u64, String)>>,
    forge_automerge_ok: Cell<bool>,
    forge_calls: RefCell<Vec<String>>,
    cancels: RefCell<Vec<(String, String)>>,
    cancel_rc: Cell<i32>,
    /// The registry's rows as `(state\ttest\tbead, until)`; a row is denied before its `until`.
    deny: RefCell<Vec<(String, u64)>>,
    /// The `image_check` answer, and the revs it was asked about.
    image: RefCell<ImageCheck>,
    image_checks: RefCell<Vec<String>>,
    /// The repository each image check named.
    image_repos: RefCell<Vec<String>>,
    /// tip → what `lint` answers (default: passed), and the tips it was asked about.
    lints: RefCell<HashMap<String, (i32, String)>>,
    lint_calls: RefCell<Vec<String>>,
    /// The test review: sessions started (`bead tip`), the review a tip has, what `review_wait` ends
    /// it with (None: it is still running at the cutoff), and who ended it.
    review_starts: RefCell<Vec<String>>,
    reviews: RefCell<HashMap<String, gate::test_review::record::Record>>,
    review_ends_with: RefCell<Option<gate::test_review::record::Record>>,
    review_ended: RefCell<Vec<(String, gate::test_review::record::EndedBy)>>,
    review_waits: RefCell<Vec<u64>>,
    /// The refutation question: what the judge was asked (`send-back | refutation | test`) and its scripted ruling (none: no ruling).
    ruling_asks: RefCell<Vec<String>>,
    ruling: RefCell<Option<gate::ports::Refuted>>,
    wrong_counted: Cell<u32>,
}

impl FakeTools {
    fn trace(&self) -> Vec<String> {
        self.trace.borrow().clone()
    }
    fn result_of(&self, br: &str) -> (i32, String) {
        self.gates.borrow().get(br).cloned().unwrap_or((
            0,
            "gate: VERDICT=PASS reason=ok branch=x repo=spira suite=-\n".into(),
        ))
    }
}

impl Tools for FakeTools {
    fn review_gate_passed(&self, bead: &str, tip: &str) {
        if let Some(r) = self.reviews.borrow_mut().get_mut(&format!("{bead} {tip}")) {
            r.gate_passed = true;
        }
    }
    fn review_keep(&self, rec: &gate::test_review::record::Record) {
        self.reviews
            .borrow_mut()
            .insert(format!("{} {}", rec.bead, rec.tip), rec.clone());
    }
    fn judge_refutation(
        &self,
        ask: &gate::ports::RefuteAsk,
    ) -> Result<gate::ports::Refuted, String> {
        self.ruling_asks.borrow_mut().push(format!(
            "{} | {} | {}",
            ask.send_back, ask.refutation, ask.test
        ));
        self.ruling
            .borrow()
            .clone()
            .ok_or_else(|| "the judge missed its deadline".to_string())
    }
    fn wrong_send_back_counted(&self) {
        self.wrong_counted.set(self.wrong_counted.get() + 1);
    }
    fn review_start(&self, _: &str, bead: &str, tip: &str) {
        self.review_starts
            .borrow_mut()
            .push(format!("{bead} {tip}"));
    }
    fn review_look(&self, bead: &str, tip: &str) -> Option<gate::test_review::record::Record> {
        self.reviews.borrow().get(&format!("{bead} {tip}")).cloned()
    }
    fn review_wait(
        &self,
        bead: &str,
        tip: &str,
        until: u64,
    ) -> Option<gate::test_review::record::Record> {
        self.review_waits.borrow_mut().push(until);
        if let Some(done) = self.review_ends_with.borrow_mut().take() {
            self.reviews
                .borrow_mut()
                .insert(format!("{bead} {tip}"), done);
        }
        self.review_look(bead, tip)
    }
    fn review_end(&self, bead: &str, tip: &str, by: gate::test_review::record::EndedBy) {
        self.review_ended.borrow_mut().push((bead.into(), by));
        if let Some(r) = self.reviews.borrow_mut().get_mut(&format!("{bead} {tip}")) {
            r.state = gate::test_review::record::State::Ended;
            r.verdict = "none".into();
            r.ended_by = Some(by);
        }
    }
    fn deny_list(&self) -> Result<String, String> {
        let now = self.clock.borrow().as_ref().map_or(0, |c| c.t.get());
        Ok(self
            .deny
            .borrow()
            .iter()
            .filter(|(_, until)| now < *until)
            .map(|(row, until)| format!("{row}\t{until}\n"))
            .collect())
    }
    fn lint(&self, tip: &str, _: &Path) -> (i32, String) {
        self.lint_calls.borrow_mut().push(tip.into());
        self.lints
            .borrow()
            .get(tip)
            .cloned()
            .unwrap_or((0, String::new()))
    }
    fn pressure(&self) -> String {
        self.pressure.borrow().clone()
    }
    fn image_check(&self, repo: &str, _: &Path, rev: &str) -> ImageCheck {
        self.image_repos.borrow_mut().push(repo.into());
        self.image_checks.borrow_mut().push(rev.into());
        self.image.borrow().clone()
    }
    fn gate(&self, br: &str, _: &str, wait: &str, bead: &str) -> (i32, String) {
        self.gate_calls
            .borrow_mut()
            .push((br.into(), wait.into(), bead.into()));
        self.trace.borrow_mut().push(format!("serial {br}"));
        if let Some(c) = self.clock.borrow().as_ref() {
            c.t.set(c.t.get() + self.gate_cost.get());
        }
        self.result_of(br)
    }
    fn gate_start(&self, br: &str, _: &str, wait: &str, bead: &str) -> u64 {
        self.gate_calls
            .borrow_mut()
            .push((br.into(), wait.into(), bead.into()));
        let t = self.next_ticket.get() + 1;
        self.next_ticket.set(t);
        self.running.borrow_mut().push((t, br.into()));
        self.trace.borrow_mut().push(format!("start {br}"));
        let n = self.running.borrow().len();
        self.max_running.set(self.max_running.get().max(n));
        t
    }
    fn gate_wait_any(&self) -> Option<(u64, i32, String)> {
        let mut run = self.running.borrow_mut();
        if run.is_empty() {
            return None;
        }
        let first = self
            .finish_first
            .borrow()
            .iter()
            .find_map(|f| run.iter().position(|(_, b)| b == f));
        let (t, br) = run.remove(first.unwrap_or(0));
        drop(run);
        self.finish_first.borrow_mut().retain(|f| f != &br);
        if let Some(c) = self.clock.borrow().as_ref() {
            c.t.set(c.t.get() + self.gate_cost.get());
        }
        self.trace.borrow_mut().push(format!("done {br}"));
        let (rc, out) = self.result_of(&br);
        Some((t, rc, out))
    }
    fn gate_slots_free(&self, _: usize) -> Option<usize> {
        self.probes.set(self.probes.get() + 1);
        self.slots_free.get()
    }
    fn gate_cancel(&self, bead: &str, why: &str) -> (i32, String) {
        self.cancels.borrow_mut().push((bead.into(), why.into()));
        (
            self.cancel_rc.get(),
            if self.cancel_rc.get() == 0 {
                String::new()
            } else {
                "nothing to cancel".into()
            },
        )
    }
    fn confine(&self, id: &str, _: &str, _: &Path, _: &str, _: &str) -> (i32, String) {
        self.confine
            .borrow()
            .get(id)
            .cloned()
            .unwrap_or((0, String::new()))
    }
    fn skew_refresh(&self, repo: &Path, flags: &[&str]) -> String {
        self.skews
            .borrow_mut()
            .push((repo.into(), flags.iter().map(|f| f.to_string()).collect()));
        String::new()
    }
    fn ensure(&self, _: &Path) -> Vec<String> {
        Vec::new()
    }
    fn rebase_stale(&self, id: &str, repo: &str) -> i32 {
        self.rebased.borrow_mut().push(format!("{id} {repo}"));
        self.rebase_rc.get()
    }
    fn forge_pr_state(&self, _: &Path, selector: &str) -> Option<String> {
        self.forge_calls
            .borrow_mut()
            .push(format!("pr-state {selector}"));
        self.forge_pr_state.borrow().get(selector).cloned()
    }
    fn forge_pr_create(
        &self,
        _: &Path,
        head: &str,
        base: &str,
        title: &str,
        _: &str,
    ) -> Result<u64, String> {
        self.forge_calls
            .borrow_mut()
            .push(format!("pr-create {head} {base} {title}"));
        self.forge_pr_create_n.get().ok_or_else(String::new)
    }
    fn forge_pr_list_open(&self, _: &Path) -> Vec<(u64, String)> {
        self.forge_calls.borrow_mut().push("pr-list-open".into());
        self.forge_pr_list_open.borrow().clone()
    }
    fn forge_pr_mergeability(&self, _: &Path, _: &str) -> Option<String> {
        None
    }
    fn forge_pr_red(&self, _: &Path, _: &str) -> Option<crate::ports::PrRed> {
        None
    }
    fn forge_pr_automerge(&self, _: &Path, selector: &str) -> Result<(), String> {
        self.forge_calls
            .borrow_mut()
            .push(format!("pr-automerge {selector}"));
        if self.forge_automerge_ok.get() {
            Ok(())
        } else {
            Err(String::new())
        }
    }
}

#[derive(Default)]
struct FakeProcs {
    live: RefCell<HashSet<String>>,
}
impl Procs for FakeProcs {
    fn holder_alive(&self, id: &str) -> bool {
        self.live.borrow().contains(id)
    }
}

#[derive(Default)]
struct FakeLc {
    answers: RefCell<HashMap<String, bool>>,
    probes: Cell<u32>,
    down: RefCell<Option<String>>,
    certified: RefCell<Vec<String>>,
    reds: RefCell<Vec<String>>,
    refuse_pass: Cell<bool>,
    refuse_nothing: Cell<bool>,
    held_tip: RefCell<Option<String>>,
    resubmits: RefCell<Vec<String>>,
    holds: RefCell<Vec<String>>,
    unholds: RefCell<Vec<String>>,
    refuse_unhold: Cell<bool>,
    red_withdrawn: Cell<bool>,
    waiting: RefCell<Vec<(String, String)>>,
    /// When each waiting row entered its state.
    since: RefCell<HashMap<String, u64>>,
    /// The live lifecycle states a re-read sees, shared with [`FakeBeads`].
    states: std::rc::Rc<RefCell<HashMap<String, String>>>,
    rejudge_reds: RefCell<Vec<String>>,
    /// The rows of [`FakeBeads`].
    rows: std::rc::Rc<RefCell<HashMap<String, BeadRow>>>,
}
impl crate::lifecycle::Lc for FakeLc {
    fn answer_to(&self, subject: &str) -> Option<bool> {
        self.answers.borrow().get(subject).copied()
    }
    fn waiting(&self) -> Result<Vec<crate::lifecycle::Waiting>, String> {
        self.probes.set(self.probes.get() + 1);
        if let Some(e) = self.down.borrow().clone() {
            return Err(e);
        }
        Ok(self
            .waiting
            .borrow()
            .iter()
            .map(|(id, tip)| {
                let row = self.rows.borrow().get(id).cloned();
                crate::lifecycle::Waiting {
                    repo: "spira".into(),
                    id: id.clone(),
                    tip: tip.clone(),
                    state: row.as_ref().map(|b| b.state.clone()).unwrap_or_default(),
                    since: self.since.borrow().get(id).copied(),
                    held: row.is_some_and(|b| !b.holds.is_empty()),
                }
            })
            .collect())
    }
    fn submitted_or_rework(&self) -> Result<Vec<String>, String> {
        if let Some(e) = self.down.borrow().clone() {
            return Err(e);
        }
        Ok(self
            .rows
            .borrow()
            .values()
            .filter(|b| b.state == "SUBMITTED" || b.state == "REWORK")
            .map(|b| b.id.clone())
            .collect())
    }
    fn certify(&self, id: &str, tip: &str, outcome: &str, _: &str) -> Result<String, String> {
        self.certified
            .borrow_mut()
            .push(format!("{id} {tip} {outcome}"));
        if outcome == "rejudged" {
            self.states
                .borrow_mut()
                .insert(id.into(), "SUBMITTED".into());
        }
        let mismatched = self.held_tip.borrow().as_deref().is_some_and(|h| h != tip);
        if (outcome == "pass" && (self.refuse_pass.get() || mismatched))
            || (outcome == "nothing" && (self.refuse_nothing.get() || mismatched))
        {
            return Err("spira-lc certify exited 3: refused".into());
        }
        Ok("applied".into())
    }
    fn rejudge_red(
        &self,
        id: &str,
        tip: &str,
        red: &crate::lifecycle::Red,
    ) -> Result<String, String> {
        self.rejudge_reds
            .borrow_mut()
            .push(format!("{id} {tip} {} deny={}", red.reason, red.deny));
        Ok("applied".into())
    }
    fn certify_red(
        &self,
        id: &str,
        tip: &str,
        red: &crate::lifecycle::Red,
    ) -> Result<crate::lifecycle::RedAnswer, String> {
        let crate::lifecycle::Red {
            reason,
            step,
            message,
            ..
        } = red;
        self.reds
            .borrow_mut()
            .push(format!("{id} {tip} {reason} step={step} message={message}"));
        if self.red_withdrawn.get() {
            return Ok(crate::lifecycle::RedAnswer::Withdrawn("withdrawn".into()));
        }
        self.certify(id, tip, "red", reason)
            .map(crate::lifecycle::RedAnswer::Recorded)
    }
    fn unhold(&self, id: &str, kind: &str) -> Result<String, String> {
        if self.refuse_unhold.get() {
            return Err("spira-lc unhold exited 3: refused".into());
        }
        self.unholds.borrow_mut().push(format!("{id} {kind}"));
        Ok("applied".into())
    }
    fn resubmit(&self, id: &str, tip: &str) -> Result<String, String> {
        self.resubmits.borrow_mut().push(format!("{id} {tip}"));
        Ok("applied".into())
    }
    fn resubmit_submitted(&self, id: &str, tip: &str) -> Result<String, String> {
        self.resubmits.borrow_mut().push(format!("{id} {tip}"));
        if self.refuse_pass.get() {
            return Err("spira-lc resubmit-submitted exited 3: refused".into());
        }
        *self.held_tip.borrow_mut() = Some(tip.to_string());
        Ok("applied".into())
    }
}

#[derive(Default)]
struct FakeClock {
    t: Cell<u64>,
}
impl Clock for FakeClock {
    fn now(&self) -> u64 {
        self.t.get()
    }
    fn sleep(&self, _: u64) {}
}

// ──────────────────────────────────────────────────────────────────────────────
// Harness
// ──────────────────────────────────────────────────────────────────────────────

struct H {
    dir: crate::testutil::TmpDir,
    s: Settings,
    repos: Vec<RepoRow>,
    beads: FakeBeads,
    git: FakeGit,
    lib: FakeLib,
    tools: FakeTools,
    procs: FakeProcs,
    clock: std::rc::Rc<FakeClock>,
    lc: FakeLc,
    out: Reporter,
    /// What the gate queue said, in order.
    said: std::sync::Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>,
    refs: spira_pub::refs::RefBus,
    bus: spira_pub::report::Bus,
    sink: spira_otel::metrics::MetricsSink,
}

fn repo_row(dir: &Path, name: &str, mode: LandMode) -> RepoRow {
    let path = dir.join(name);
    fs::create_dir_all(path.join(".git")).unwrap();
    let (landref, fq, remote, branch, forge) = match mode {
        LandMode::QueueLocal => (
            "local/main",
            "local/main",
            None,
            "main",
            "refs/remotes/origin/main",
        ),
        _ => (
            "origin/main",
            "refs/remotes/origin/main",
            Some("origin".to_string()),
            "main",
            "refs/remotes/origin/main",
        ),
    };
    RepoRow {
        name: name.into(),
        path,
        mode,
        landref: Some(landref.into()),
        base_fq: Some(fq.into()),
        base_remote: remote,
        base_branch: branch.into(),
        forge_ref: Some(forge.into()),
        gate_column: String::new(),
    }
}

impl H {
    fn new(mode: LandMode) -> H {
        let dir = tmpdir("pass");
        let s = Settings::for_run(dir.join("run"));
        fs::create_dir_all(&s.run).unwrap();
        let repos = vec![repo_row(&dir, "spira", mode)];
        let clock = std::rc::Rc::new(FakeClock { t: Cell::new(1000) });
        let tools = FakeTools::default();
        *tools.clock.borrow_mut() = Some(clock.clone());
        let out = Reporter::capture(Some(s.run.join("landing.progress")));
        let beads = FakeBeads::default();
        let lc = FakeLc {
            states: beads.reread.clone(),
            rows: beads.rows.clone(),
            ..Default::default()
        };
        H {
            dir,
            s,
            repos,
            beads,
            git: FakeGit::default(),
            lib: FakeLib::default(),
            tools,
            procs: FakeProcs::default(),
            clock,
            lc,
            out,
            said: Default::default(),
            refs: spira_pub::refs::RefBus::off(),
            bus: spira_pub::report::Bus::Off,
            sink: spira_otel::metrics::MetricsSink::new(
                None,
                "t",
                std::time::Duration::from_secs(1),
            ),
        }
    }
    fn bead(&self, id: &str, status: &str, labels: &[&str]) -> BeadRow {
        let b = BeadRow {
            id: id.into(),
            state: lc_word(status),
            repo: "spira".into(),
            labels: labels.iter().map(|s| s.to_string()).collect(),
            superseded: false,
            closed_at: "2026-09-01".into(),
            priority: 2,
            external_ref: None,
            title: String::new(),
            notes: Vec::new(),
            express: labels.contains(&"express"),
            holds: Vec::new(),
            issue_match: None,
            reason: None,
            red: None,
        };
        self.beads.rows.borrow_mut().insert(id.into(), b.clone());
        b
    }
    fn closed(&self, id: &str, tip: &str) {
        self.bead(id, "closed", &[]);
        self.git.add(&format!("spira/{id}"), tip);
    }
    fn pass(&self) -> Pass<'_> {
        self.pass_with(&self.tools)
    }
    fn gate_say(&self) -> crate::gateq::Say {
        let said = self.said.clone();
        std::sync::Arc::new(move |topic, payload| {
            said.lock()
                .unwrap()
                .push((topic.to_string(), payload.clone()))
        })
    }
    fn pass_with<'p>(&'p self, tools: &'p dyn Tools) -> Pass<'p> {
        Pass {
            s: &self.s,
            repos: &self.repos,
            beads: &self.beads,
            git: &self.git,
            lib: &self.lib,
            tools,
            procs: &self.procs,
            clock: &*self.clock,
            lc: &self.lc,
            lc_state: std::cell::OnceCell::new(),
            out: &self.out,
            gate_say: self.gate_say(),
            refs: &self.refs,
            files: Files::new(&self.s.run),
            bus: self.bus.clone(),
            start: 1000,
            pid: 4242,
            sink: self.sink.clone(),
            landed: Default::default(),
            swept: Cell::new(0),
            swept_conflict: Cell::new(0),
            settled_from_memory: Cell::new(0),
            graphs: Default::default(),
            fetched: Default::default(),
        }
    }
    fn run(&self) {
        self.pass().run();
    }
    fn logged(&self, needle: &str) -> bool {
        self.out.lines().iter().any(|l| l.contains(needle))
    }
    fn mailbox(&self) -> String {
        fs::read_to_string(self.s.run.join("landing.progress")).unwrap_or_default()
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Queue certification (§4.2)
// ──────────────────────────────────────────────────────────────────────────────

/// sp-mve9i: a bd row is content. Neither bd's status nor the retired submitted label makes
/// a bead handed on; its state is `-` until the lifecycle row is joined onto it.
#[test_id(t8ausyr)]
#[test]
fn a_bd_row_is_content_and_carries_no_state() {
    let v = serde_json::json!({"id":"sp-a","status":"closed","labels":["spira-submitted","repo:spira"],"priority":1});
    let b = BeadRow::from_json(&v, "home").unwrap();
    assert_eq!((b.state.as_str(), b.repo.as_str()), ("-", "spira"));
    assert!(!b.handed_on());
    let sup =
        serde_json::json!({"id":"sp-b","status":"closed","dependencies":[{"type":"supersedes"}]});
    let b = BeadRow::from_json(&sup, "home").unwrap();
    assert!(b.superseded);
    assert_eq!(
        (b.repo.as_str(), b.closed_at.as_str(), b.priority),
        ("home", "9999-99-99", 9999)
    );
}

#[test_id(tshdeb6)]
#[test]
// covers: UC-gate-diag-01
fn a_red_gate_reopens_with_the_gates_own_words_and_marks_red() {
    let h = H::new(LandMode::QueueLocal);
    h.closed("sp-a", "t1");
    let out = (1..=25)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\ngate: VERDICT=FAIL reason=suite-red branch=spira/sp-a repo=spira suite=test-x.sh\n";
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (1, out));
    h.run();
    let reopen = h.lib.find("reopen sp-a cert-gate-red");
    assert!(
        reopen.contains("The branch carries 2 commit(s)"),
        "{reopen}"
    );
    assert!(
        reopen.contains("line 7\n") && !reopen.contains("line 6\n"),
        "tail -20: {reopen}"
    );
    assert!(h.lib.has("event bead.reopened sp-a"));
    assert_eq!(
        h.mailbox(),
        "reopened sp-a — failed the certification gate\n"
    );
}

#[test_id(tayzuj9)]
#[test]
fn a_bead_reopened_while_its_gate_ran_is_not_reopened_or_certified() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.closed("sp-b", "t2");
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (1, "boom\n".into()));
    h.beads
        .reread
        .borrow_mut()
        .insert("sp-a".into(), "in_progress".into());
    h.beads
        .reread
        .borrow_mut()
        .insert("sp-b".into(), "open".into());
    h.run();
    assert!(!h.lib.has("reopen"));
    assert!(h.logged(
        "CHECK6 sp-a: bead is now WORKING (was closed at scan time) — not reopening spira/sp-a"
    ));
    assert!(h.logged(
        "CHECK6 sp-b: bead is now READY (was closed at scan time) — not certifying spira/sp-b"
    ));
}

#[test_id(t34y8t1)]
#[test]
fn a_base_red_incident_that_cannot_be_filed_is_logged_and_the_pass_goes_on() {
    let h = H::new(LandMode::QueueLocal);
    h.closed("sp-a", "t1");
    let out =
        "gate: VERDICT=BASE_FAIL reason=base-red branch=b repo=spira suite=test-x.sh\n".to_string();
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (76, out));
    *h.lib.incident_out.borrow_mut() = Some(Err(1));
    h.run();
    assert!(h.logged("CHECK6 spira: the base's own red was not filed: exit 1"));
    assert!(!h.lib.has("reopen"));
}

#[test_id(tgnn64b)]
#[test]
fn a_base_red_with_no_suite_name_is_keyed_by_the_base_sha() {
    let h = H::new(LandMode::QueueLocal);
    h.closed("sp-a", "t1");
    let out = "gate: VERDICT=BASE_FAIL reason=base-red branch=b repo=spira suite=-\n".to_string();
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (76, out));
    h.run();
    let inc = h.lib.find("incident ");
    assert!(
        inc.starts_with("incident base-suite-red spira basefail:spira:-@"),
        "{inc}"
    );
    assert!(
        !inc.split_whitespace()
            .nth(1)
            .is_some_and(|l| l.split(',').any(|x| x == "plan")),
        "a base-red incident is never claimable plan work: {inc}"
    );
    assert!(!inc.contains("basefail:spira:- "), "{inc}");
}

// covers: UC-landing-merge-queue-10
#[test_id(tuivg1j)]
#[test]
fn a_red_base_files_one_incident_per_repository_per_pass_and_charges_nobody() {
    let h = H::new(LandMode::QueueLocal);
    h.closed("sp-a", "t1");
    h.closed("sp-b", "t2");
    let out = "--- base\ntest-x.sh RED\ngate: VERDICT=BASE_FAIL reason=base-red branch=b repo=spira suite=test-x.sh\n".to_string();
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (76, out.clone()));
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-b".into(), (76, out));
    h.run();
    assert_eq!(h.lib.count("incident "), 1);
    let inc = h.lib.find("incident ");
    assert!(inc.starts_with("incident base-suite-red spira basefail:spira:test-x.sh spira's own gate fails against local/main — nothing can land"), "{inc}");
    assert!(
        inc.contains("  failing suite    test-x.sh\n  gate verdict     BASE_FAIL (base-red)"),
        "{inc}"
    );
    assert!(h.logged("CHECK6 spira: the base's own red is sp-inc1 (suite test-x.sh)"));
    assert!(!h.lib.has("reopen"));
    assert!(h.logged("CHECK6 sp-a: held — the base fails its own gate (suite test-x.sh)"));
}

// covers: UC-landing-merge-queue-10
#[test_id(t300pf2)]
#[test]
fn a_branch_held_behind_a_red_base_is_certified_on_the_pass_after_the_base_is_green() {
    let h = H::new(LandMode::QueueLocal);
    h.closed("sp-a", "t1");
    let red = "--- base\ntest-x.sh RED\ngate: VERDICT=BASE_FAIL reason=base-red branch=b repo=spira suite=test-x.sh\n";
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (76, red.into()));
    h.run();
    assert!(
        !h.mailbox().contains("certified spira/sp-a"),
        "held, not certified"
    );
    assert!(!h.lib.has("reopen"));
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (0, "gate: VERDICT=PASS\n".into()));
    h.run();
    assert!(
        h.mailbox().contains("certified spira/sp-a"),
        "{}",
        h.mailbox()
    );
}

#[test_id(tmeryp0)]
#[test]
fn a_refused_base_fix_gatepass_is_not_offered_again_for_the_same_tip() {
    let h = H::new(LandMode::QueueLocal);
    let mut fix = h.bead("sp-fix", "SUBMITTED", &[]);
    fix.external_ref = Some("basefail:spira:test-x.sh".into());
    h.beads.rows.borrow_mut().insert("sp-fix".into(), fix);
    h.git.add("spira/sp-fix", "tf");
    let out = "--- base\ntest-x.sh RED\n--- this branch\ntest-x.sh ok\ngate: VERDICT=BASE_FAIL reason=base-red branch=b repo=spira suite=test-x.sh\n";
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-fix".into(), (76, out.into()));
    h.lc.refuse_pass.set(true);
    h.run();
    h.run();
    assert_eq!(h.tools.gate_calls.borrow().len(), 1);
    assert!(h.logged("lifecycle already refused GatePass"));
}

#[test_id(t03rnax)]
#[test]
fn a_base_fix_green_on_its_suite_is_certified_first_and_despite_the_budget() {
    let mut h = H::new(LandMode::QueueLocal);
    h.s.land_maxsec = 3600;
    h.s.gate_reserve = 2700;
    h.clock.t.set(1000 + 3000); // past the reserve: ordinary branches are cut
    h.closed("sp-a", "t1");
    let mut fix = h.bead("sp-fix", "closed", &[]);
    fix.external_ref = Some("basefail:spira:test-x.sh".into());
    fix.priority = 4;
    h.beads.rows.borrow_mut().insert("sp-fix".into(), fix);
    h.git.add("spira/sp-fix", "tf");
    let out = "--- base\ntest-x.sh RED\n--- this branch\ntest-x.sh ok\ngate: VERDICT=BASE_FAIL reason=base-red branch=b repo=spira suite=test-x.sh\n";
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-fix".into(), (76, out.into()));
    h.run();
    assert!(h.logged("CHECK6 spira: base-fix branch(es) at front of queue: spira/sp-fix"));
    assert!(h.logged("CHECK6 sp-fix: base-fix branch — gating despite budget exhaustion"));
    assert!(h
        .mailbox()
        .contains("certified spira/sp-fix in spira — base-fix (suite test-x.sh)"));
    assert_eq!(
        h.tools.gate_calls.borrow().len(),
        1,
        "sp-a is cut by the budget"
    );
    assert!(!h.lib.has("incident"));
}

#[test_id(t2x55ql)]
#[test]
fn a_branch_that_no_longer_merges_is_red_no_rebase_and_returned() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.tools.gates.borrow_mut().insert("spira/sp-a".into(), (1, "gate:   spira/lib.sh\ngate: VERDICT=FAIL reason=no-rebase branch=spira/sp-a repo=spira suite=-\n".into()));
    h.run();
    assert!(
        h.lib.has("reopen sp-a no-rebase"),
        "the bead is returned for a rebase, uncharged"
    );
    assert!(
        !h.lib.has("cert-gate-red"),
        "a moved base is not a judged red"
    );
    assert!(
        h.lib
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("reopen sp-a") && c.contains("gate:   spira/lib.sh")),
        "the note names the conflicting paths"
    );
    assert!(!h.lib.has("noverdict"), "a conflict is never NO_VERDICT");
}

#[test_id(tu93bfm)]
#[test]
fn a_branch_whose_conflict_the_gate_resolved_is_certified_at_its_own_tip_with_no_return() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    let out = "resolved-conflict sp-a spira/lib.sh\n\ngate: spira/sp-a conflicted with local/main; resolved by the round's rules onto abc and judged as def\ngate: VERDICT=PASS reason=ok branch=spira/sp-a repo=spira suite=-\n";
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (0, out.into()));
    h.run();
    assert!(
        h.mailbox().contains("certified spira/sp-a"),
        "{}",
        h.mailbox()
    );
    assert!(!h.lib.has("reopen"));
    assert!(!h.lib.has("cert-gate-red"));
    assert!(!h.lib.has("rework"));
}

#[test_id(tahbpqx)]
#[test]
fn a_base_fix_for_a_fence_red_base_certifies_on_a_fully_green_branch() {
    let mut h = H::new(LandMode::QueueLocal);
    h.s.land_maxsec = 3600;
    h.s.gate_reserve = 2700;
    h.clock.t.set(1000 + 3000); // past the reserve: ordinary branches are cut
    h.closed("sp-a", "t1");
    let mut fix = h.bead("sp-fix", "closed", &[]);
    fix.external_ref = Some("basefail:spira:-".into());
    fix.priority = 4;
    h.beads.rows.borrow_mut().insert("sp-fix".into(), fix);
    h.git.add("spira/sp-fix", "tf");
    let out = "--- base\ninventory.sh FAILED\n--- this branch\ntest-x.sh ok\ngate: VERDICT=BASE_FAIL reason=base-red branch=b repo=spira suite=-\n";
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-fix".into(), (76, out.into()));
    h.run();
    assert!(h.logged("CHECK6 sp-fix: base-fix branch — gating despite budget exhaustion"));
    assert!(h
        .mailbox()
        .contains("certified spira/sp-fix in spira — base-fix (suite -)"));
    assert!(!h.lib.has("incident"));
}

#[test_id(t4ydqbp)]
#[test]
fn an_over_cap_gate_is_counted_as_a_no_verdict_and_gated_again_once_the_backoff_passes() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    let out = "gate: VERDICT=FAIL reason=over-cap branch=b repo=spira suite=- (killed)\n";
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (1, out.into()));
    h.run();
    assert!(h.lib.has("noverdict sp-a spira over-cap"));
    assert!(!h.lib.has("reopen"));
    h.tools.gates.borrow_mut().insert(
        "spira/sp-a".into(),
        (
            0,
            "gate: VERDICT=PASS reason=ok branch=b repo=spira suite=-\n".into(),
        ),
    );
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    assert!(
        h.mailbox().contains("certified spira/sp-a"),
        "the same tip was gated again"
    );
}

#[test_id(tbase02)]
#[test]
fn a_base_untestable_tip_is_gated_again_only_when_the_tip_or_the_base_moves() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.git
        .shas
        .borrow_mut()
        .insert("origin/main".into(), "b1".into());
    let q = crate::gateq::GateQueue::new(&h.s.run);
    file_verdict(
        &h,
        "sp-a",
        "t1",
        75,
        "gate: VERDICT=NO_VERDICT reason=base-untestable branch=b repo=spira suite=-\n",
    );
    h.run();
    assert!(
        h.logged("not gated again until the tip or"),
        "{:?}",
        h.out.lines()
    );
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    assert!(q.queued().is_empty(), "{:?}", h.out.lines());
    h.git
        .shas
        .borrow_mut()
        .insert("origin/main".into(), "b2".into());
    h.run();
    assert_eq!(q.queued().len(), 1, "{:?}", h.out.lines());
}

#[test_id(tbase03)]
#[test]
fn a_base_untestable_hold_does_not_bind_a_new_tip_at_the_same_base() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.git
        .shas
        .borrow_mut()
        .insert("origin/main".into(), "b1".into());
    let q = crate::gateq::GateQueue::new(&h.s.run);
    file_verdict(
        &h,
        "sp-a",
        "t1",
        75,
        "gate: VERDICT=NO_VERDICT reason=base-untestable branch=b repo=spira suite=-\n",
    );
    h.run();
    assert!(q.queued().is_empty(), "{:?}", h.out.lines());
    h.git.refs.borrow_mut().retain(|(b, _)| b != "spira/sp-a");
    h.git.add("spira/sp-a", "t2");
    h.run();
    assert!(
        q.queued().iter().any(|j| j.tip == "t2"),
        "{:?}",
        h.out.lines()
    );
}

#[test_id(tbase04)]
#[test]
fn a_base_untestable_verdict_with_an_unreadable_base_keeps_the_plain_backoff() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    file_verdict(
        &h,
        "sp-a",
        "t1",
        75,
        "gate: VERDICT=NO_VERDICT reason=base-untestable branch=b repo=spira suite=-\n",
    );
    h.run();
    assert!(
        !h.logged("not gated again until the tip or"),
        "{:?}",
        h.out.lines()
    );
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    assert_eq!(q.queued().len(), 1, "{:?}", h.out.lines());
}

#[test_id(thk3tsr)]
#[test]
fn no_verdict_is_counted_by_the_seam_and_never_reopens() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.tools.gates.borrow_mut().insert(
        "spira/sp-a".into(),
        (
            75,
            "gate: VERDICT=NO_VERDICT reason=lock-timeout branch=b repo=spira suite=-\n".into(),
        ),
    );
    h.run();
    assert!(h.lib.has("noverdict sp-a spira lock-timeout NO_VERDICT"));
    assert!(!h.lib.has("reopen"));
    assert!(
        h.tools.rebased.borrow().is_empty(),
        "only a conflict goes to rebase-stale"
    );
}

#[test_id(tt3908f)]
#[test]
fn a_submitted_bead_in_a_round_with_no_gate_is_not_escalated_as_unjudgeable() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.beads.batched.borrow_mut().insert("sp-a".into());
    h.tools.gates.borrow_mut().insert(
        "spira/sp-a".into(),
        (
            75,
            "gate: VERDICT=NO_VERDICT reason=gate-not-found branch=b repo=spira suite=-\n".into(),
        ),
    );
    for _ in 0..=h.s.noverdict_max {
        h.run();
    }
    assert!(
        !h.lib.has("noverdict"),
        "the round judges it; a missing per-bead gate is not a fault"
    );
    assert!(!h.lib.has("reopen"));
    assert!(h.logged("is in a round — the round judges it, no per-bead gate"));
}

#[test_id(tbrj9to)]
#[test]
fn a_submitted_bead_in_no_round_with_no_gate_is_escalated_only_after_the_grace() {
    let mut h = H::new(LandMode::Queue);
    h.s.unrounded_grace = 7;
    h.closed("sp-a", "t1");
    h.tools.gates.borrow_mut().insert(
        "spira/sp-a".into(),
        (
            75,
            "gate: VERDICT=NO_VERDICT reason=gate-not-found branch=b repo=spira suite=-\n".into(),
        ),
    );
    for _ in 0..=h.s.noverdict_max {
        h.run();
    }
    assert!(
        !h.lib.has("noverdict"),
        "inside the grace the bead is still awaiting its first cut"
    );
    h.clock
        .t
        .set(h.clock.t.get() + h.s.unrounded_grace as u64 + 1);
    h.run();
    assert!(h.lib.has("noverdict sp-a spira gate-not-found NO_VERDICT"));
}

#[test_id(t7ukhni)]
#[test]
fn a_missing_gate_is_the_only_no_verdict_the_unrounded_grace_quiets() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.tools.gates.borrow_mut().insert(
        "spira/sp-a".into(),
        (
            75,
            "gate: VERDICT=NO_VERDICT reason=lock-timeout branch=b repo=spira suite=-\n".into(),
        ),
    );
    h.run();
    assert!(h.lib.has("noverdict sp-a spira lock-timeout NO_VERDICT"));
}

#[test_id(t62yccg)]
#[test]
fn a_bead_that_was_in_a_round_starts_its_unrounded_wait_again() {
    let mut h = H::new(LandMode::Queue);
    h.s.unrounded_grace = 7;
    h.closed("sp-a", "t1");
    h.tools.gates.borrow_mut().insert(
        "spira/sp-a".into(),
        (
            75,
            "gate: VERDICT=NO_VERDICT reason=gate-not-found branch=b repo=spira suite=-\n".into(),
        ),
    );
    h.run();
    h.clock
        .t
        .set(h.clock.t.get() + h.s.unrounded_grace as u64 + 1);
    h.beads.batched.borrow_mut().insert("sp-a".into());
    h.run();
    h.beads.batched.borrow_mut().clear();
    h.run();
    assert!(!h.lib.has("noverdict"), "leaving a round restarts the wait");
}

fn retip(h: &H, br: &str, tip: &str) {
    h.git.refs.borrow_mut().retain(|(b, _)| b != br);
    h.git.add(br, tip);
}

const DIED: &str = "build:68-129,test:77-215\ngate: VERDICT=NO_VERDICT reason=died branch=b repo=spira suite=- ran=300s\n";

fn case_of(h: &H, br: &str, tip: &str) -> (PathBuf, spira_config::gate_death::Case) {
    let path = spira_config::gate_death::case_path(&h.s.run, br, tip);
    let case = spira_config::gate_death::read_case(&path)
        .unwrap_or_else(|e| panic!("no case for {br} at {tip}: {e}"));
    (path, case)
}

/// The mender's answer, left through the same function its verb calls.
fn answer(
    h: &H,
    br: &str,
    tip: &str,
    kind: spira_config::gate_death::Kind,
    diagnosis: &str,
    evidence: &str,
) -> Result<(), String> {
    let (path, _) = case_of(h, br, tip);
    spira_config::gate_death::write_answer(&path, h.clock.t.get(), kind, diagnosis, evidence)
}

/// A branch whose gate has died twice, the second death awaiting its mender's answer.
fn died_twice(h: &H) {
    h.closed("sp-a", "t1");
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (75, DIED.into()));
    h.run();
    retip(h, "spira/sp-a", "t2");
    h.run();
}

#[test_id(tanscal)]
#[test]
fn a_gate_that_dies_twice_on_one_bead_records_nothing_and_asks_a_mender_with_both_deaths() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (75, DIED.into()));
    *h.tools.pressure.borrow_mut() = "cpu some avg10=1.00 avg60=2.00 avg300=3.00 total=1".into();
    h.run();
    assert_eq!(
        *h.lc.certified.borrow(),
        vec!["sp-a t1 infra"],
        "one dead gate is still infrastructure"
    );
    assert!(h
        .lib
        .calls
        .borrow()
        .iter()
        .all(|c| !c.starts_with("diagnose")));
    retip(&h, "spira/sp-a", "t2");
    h.run();
    h.run();
    assert_eq!(
        *h.lc.certified.borrow(),
        vec!["sp-a t1 infra"],
        "the second death records nothing yet"
    );
    assert!(!h.lib.has("reopen"));
    assert_eq!(
        h.lib.count("diagnose sp-a t2"),
        1,
        "{:?}",
        h.lib.calls.borrow()
    );
    let (_, case) = case_of(&h, "spira/sp-a", "t2");
    assert_eq!(case.deaths.len(), 2);
    assert!(
        case.deaths
            .iter()
            .all(|d| d.phases == "build:68-129,test:77-215" && d.pressure.contains("avg300=3.00")),
        "{:?}",
        case.deaths
    );
}

#[test_id(t4yd2rq)]
#[test]
fn every_judged_gate_run_is_kept_in_the_ledger_the_menders_gates_tool_reads() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.closed("sp-b", "t2");
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (75, DIED.into()));
    h.tools.gates.borrow_mut().insert(
        "spira/sp-b".into(),
        (
            0,
            "gate: VERDICT=PASS reason=ok branch=b repo=spira suite=- ran=120s\n".into(),
        ),
    );
    h.run();
    let ledger = fs::read_to_string(spira_config::gate_death::ledger_gate_runs(&h.s.run)).unwrap();
    let t = h.clock.t.get();
    let mut lines: Vec<&str> = ledger.lines().collect();
    lines.sort();
    assert_eq!(
        lines,
        vec![
            spira_config::gate_death::gate_run_line(
                t,
                "spira/sp-a",
                "t1",
                "NO_VERDICT",
                "died",
                "300s"
            )
            .as_str(),
            spira_config::gate_death::gate_run_line(t, "spira/sp-b", "t2", "PASS", "ok", "120s")
                .as_str(),
        ]
    );
}

#[test_id(t8sfu4o)]
#[test]
fn a_branch_verdict_records_red_and_reopens_with_the_diagnosis_and_the_gates_tail() {
    let h = H::new(LandMode::Queue);
    died_twice(&h);
    answer(
        &h,
        "spira/sp-a",
        "t2",
        spira_config::gate_death::Kind::Branch,
        "the test hangs at its second await",
        "phases show test:77-215 on both runs while sccache was healthy",
    )
    .unwrap();
    h.run();
    assert_eq!(
        *h.lc.certified.borrow(),
        vec!["sp-a t1 infra", "sp-a t2 red"]
    );
    let reopen = h.lib.find("reopen sp-a cert-gate-red");
    assert!(
        reopen.contains("the test hangs at its second await")
            && reopen.contains("sccache was healthy"),
        "{reopen}"
    );
    assert!(
        reopen.contains("test:77-215") && reopen.contains("2 times"),
        "the gate's tail: {reopen}"
    );
    assert!(!reopen.contains("so the branch is the cause"), "{reopen}");
    h.run();
    assert_eq!(h.lib.count("reopen sp-a"), 1, "the verdict is applied once");
}

#[test_id(trix3p6)]
#[test]
fn a_host_verdict_records_infra_without_reopening_and_backs_the_tip_off() {
    let h = H::new(LandMode::Queue);
    died_twice(&h);
    answer(
        &h,
        "spira/sp-a",
        "t2",
        spira_config::gate_death::Kind::Host,
        "sccache was wedged for both runs",
        "the wedge ledger shows wedged across both windows",
    )
    .unwrap();
    h.run();
    assert_eq!(
        *h.lc.certified.borrow(),
        vec!["sp-a t1 infra", "sp-a t2 infra"]
    );
    assert!(!h.lib.has("reopen"));
    assert_eq!(
        h.lib.count("noverdict"),
        1,
        "only the first death was counted as no-verdict: {:?}",
        h.lib.calls.borrow()
    );
    assert!(
        h.lib.find("note sp-a").contains("sccache was wedged"),
        "{:?}",
        h.lib.calls.borrow()
    );
    let files = Files::new(&h.s.run);
    assert!(files.backing_off(
        "spira/sp-a",
        "t2",
        "",
        h.clock.t.get() + h.s.gate_backoff as u64 - 1
    ));
    assert!(!files.backing_off(
        "spira/sp-a",
        "t2",
        "",
        h.clock.t.get() + h.s.gate_backoff as u64
    ));
}

#[test_id(tdvyatc)]
#[test]
fn an_unsure_answer_a_missed_deadline_and_a_session_that_cannot_start_each_take_the_no_verdict_path(
) {
    use spira_config::gate_death::Kind;
    for how in ["unsure", "deadline", "unstartable"] {
        let mut h = H::new(LandMode::Queue);
        h.s.noverdict_max = 2;
        h.closed("sp-a", "t1");
        h.tools
            .gates
            .borrow_mut()
            .insert("spira/sp-a".into(), (75, DIED.into()));
        if how == "unstartable" {
            *h.lib.diagnosis_out.borrow_mut() = Some(Err("no session".into()));
        }
        h.run();
        h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
        h.run();
        match how {
            "unsure" => {
                answer(&h, "spira/sp-a", "t1", Kind::Unsure, "cannot tell", "").unwrap();
                h.run();
            }
            "deadline" => {
                h.clock
                    .t
                    .set(h.clock.t.get() + h.s.mender_deadline as u64 + 1);
                h.run();
            }
            _ => {}
        }
        assert!(!h.lib.has("reopen"), "{how}: {:?}", h.lib.calls.borrow());
        assert!(
            h.lc.certified.borrow().iter().all(|c| c.ends_with("infra")),
            "{how}: {:?}",
            h.lc.certified.borrow()
        );
        assert_eq!(h.lc.certified.borrow().len(), 2, "{how}");
        assert_eq!(
            h.lib.count("noverdict sp-a spira died NO_VERDICT"),
            2,
            "{how}: {:?}",
            h.lib.calls.borrow()
        );
        assert_eq!(
            h.lib.count("incident gate-unjudged"),
            1,
            "{how}: the second no-verdict on the tip reaches noverdict_max: {:?}",
            h.lib.calls.borrow()
        );
        assert!(
            Files::new(&h.s.run).backing_off("spira/sp-a", "t1", "", h.clock.t.get()),
            "{how}"
        );
    }
}

#[test_id(tldrx2u)]
#[test]
fn a_branch_or_host_answer_with_no_evidence_is_refused_and_the_tip_stays_undecided() {
    use spira_config::gate_death::Kind;
    let h = H::new(LandMode::Queue);
    died_twice(&h);
    for kind in [Kind::Branch, Kind::Host] {
        let refused = answer(&h, "spira/sp-a", "t2", kind, "it died", "  ").unwrap_err();
        assert!(refused.contains("evidence"), "{refused}");
    }
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 infra"]);
    assert!(!h.lib.has("reopen"));
    assert!(h.logged("is still being judged"));
}

#[test_id(tuizm8k)]
#[test]
fn a_tip_that_moves_while_the_mender_works_has_no_verdict_recorded() {
    use spira_config::gate_death::Kind;
    let h = H::new(LandMode::Queue);
    died_twice(&h);
    let (path, _) = case_of(&h, "spira/sp-a", "t2");
    answer(&h, "spira/sp-a", "t2", Kind::Branch, "hangs", "phases").unwrap();
    retip(&h, "spira/sp-a", "t3");
    h.tools.gates.borrow_mut().insert(
        "spira/sp-a".into(),
        (
            0,
            "gate: VERDICT=PASS reason=ok branch=b repo=spira suite=-\n".into(),
        ),
    );
    h.run();
    assert!(!h.lib.has("reopen"));
    assert!(
        !h.lc.certified.borrow().iter().any(|c| c.ends_with("red")),
        "{:?}",
        h.lc.certified.borrow()
    );
    assert!(!path.exists(), "the case for the old tip is dropped");
}

#[test_id(t5x2p8q)]
#[test]
fn a_red_fence_is_recorded_on_the_lifecycle_and_quoted_on_the_bead_by_name_and_message() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    let msg =
        "gate fixture-config: spira/testlib/complete.toml does not resolve against the landing ref";
    let out = format!("{msg}\ngate-step RED rc=1 :: fixture-config\ngate: VERDICT=FAIL reason=branch-red branch=spira/sp-a repo=spira suite=fixture-config\n");
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (1, out));
    h.run();
    assert_eq!(
        *h.lc.reds.borrow(),
        vec![format!(
            "sp-a t1 branch-red step=fixture-config message={msg}"
        )]
    );
    let note = h.lib.calls.borrow().join("\n");
    assert!(
        note.contains("Failed step: fixture-config") && note.contains(&format!("Message: {msg}")),
        "{note}"
    );
}

#[test_id(ttn0k2i)]
#[test]
fn a_gate_the_worker_saw_die_twice_asks_a_mender_on_the_first_filing_and_records_nothing() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    let twice = "gate-worker: the gate died at its cap on 2 runs: ran=298s phases=build:203\ngate: VERDICT=NO_VERDICT reason=died-twice branch=b repo=spira suite=-\n";
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (75, twice.into()));
    h.run();
    assert!(
        h.lc.certified.borrow().is_empty(),
        "{:?}",
        h.lc.certified.borrow()
    );
    assert!(!h.lib.has("reopen"));
    assert_eq!(h.lib.count("diagnose sp-a t1"), 1);
    let (_, case) = case_of(&h, "spira/sp-a", "t1");
    assert_eq!(case.deaths[0].phases, "build:203");
    assert_eq!(
        h.lib.count("event gate.died-twice"),
        0,
        "the page waits for the verdict"
    );
    answer(
        &h,
        "spira/sp-a",
        "t1",
        spira_config::gate_death::Kind::Branch,
        "the build step hangs",
        "phases=build:203 on a quiet host",
    )
    .unwrap();
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 red"]);
    assert!(h
        .lib
        .find("reopen sp-a cert-gate-red")
        .contains("build:203"));
    assert_eq!(
        h.lib.count("event gate.died-twice sp-a"),
        1,
        "the page quotes the verdict: {:?}",
        h.lib.calls.borrow()
    );
    assert!(h
        .lib
        .find("event gate.died-twice")
        .contains("the build step hangs"));
}

#[test_id(t2e55q1)]
#[test]
fn a_dead_gate_between_other_beads_dead_gates_is_not_one_beads_red() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.closed("sp-b", "t2");
    for b in ["spira/sp-a", "spira/sp-b"] {
        h.tools
            .gates
            .borrow_mut()
            .insert(b.into(), (75, DIED.into()));
    }
    h.run();
    h.run();
    assert!(
        !h.lib.has("reopen"),
        "an outage kills every gate; no bead is blamed"
    );
    assert!(h.lc.certified.borrow().iter().all(|c| c.ends_with("infra")));
}

#[test_id(t0x8z80)]
#[test]
fn a_dead_gate_with_a_pass_for_another_bead_between_is_that_beads_red() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (75, DIED.into()));
    h.run();
    h.closed("sp-b", "t2");
    h.tools.gates.borrow_mut().insert(
        "spira/sp-b".into(),
        (
            0,
            "gate: VERDICT=PASS reason=ok branch=b repo=spira suite=-\n".into(),
        ),
    );
    h.run();
    retip(&h, "spira/sp-a", "t3");
    h.run();
    answer(
        &h,
        "spira/sp-a",
        "t3",
        spira_config::gate_death::Kind::Branch,
        "the test hangs",
        "its phase ran to the cap on a healthy host",
    )
    .unwrap();
    h.run();
    assert!(h.lc.certified.borrow().iter().any(|c| c == "sp-a t3 red"));
}

#[test_id(tat00fz)]
#[test]
fn another_beads_death_voids_the_count_even_after_that_bead_passes() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (75, DIED.into()));
    h.run();
    h.bead("sp-a", "open", &[]);
    h.closed("sp-b", "t2");
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-b".into(), (75, DIED.into()));
    h.run();
    h.tools.gates.borrow_mut().insert(
        "spira/sp-b".into(),
        (
            0,
            "gate: VERDICT=PASS reason=ok branch=b repo=spira suite=-\n".into(),
        ),
    );
    h.run();
    h.bead("sp-a", "closed", &[]);
    retip(&h, "spira/sp-a", "t3");
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (75, DIED.into()));
    h.run();
    assert!(
        !h.lc.certified.borrow().iter().any(|c| c.ends_with("red")),
        "{:?}",
        h.lc.certified.borrow()
    );
}

#[test_id(trg52nt)]
#[test]
fn a_pass_between_two_dead_gates_makes_the_second_a_first_again() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (75, DIED.into()));
    h.run();
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.tools.gates.borrow_mut().insert(
        "spira/sp-a".into(),
        (
            0,
            "gate: VERDICT=PASS reason=ok branch=b repo=spira suite=-\n".into(),
        ),
    );
    h.run();
    retip(&h, "spira/sp-a", "t2");
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-a".into(), (75, DIED.into()));
    h.run();
    assert!(!h.lc.certified.borrow().iter().any(|c| c.ends_with("red")));
}

#[test_id(t8wt7lt)]
#[test]
fn a_pass_clears_the_branchs_noverdict_counters() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    let nv = h.s.run.join("noverdict");
    fs::create_dir_all(&nv).unwrap();
    fs::write(nv.join("spira-sp-a-conflict"), "2").unwrap();
    fs::write(nv.join("spira-sp-a-conflict.asked"), "").unwrap();
    fs::write(nv.join("spira-harness-fault"), "1").unwrap();
    h.run();
    assert!(
        !nv.join("spira-sp-a-conflict").exists() && !nv.join("spira-sp-a-conflict.asked").exists()
    );
    assert!(nv.join("spira-harness-fault").exists());
}

#[test_id(tvho030)]
#[test]
fn the_budget_cut_defers_the_rest_writes_the_cursor_and_escalates_at_the_threshold() {
    let mut h = H::new(LandMode::QueueLocal);
    h.s.land_maxsec = 3600;
    h.s.gate_reserve = 2700;
    h.tools.gate_cost.set(1000); // the second gate would start with 2600s left < 2700 reserve
    for (i, id) in ["sp-a", "sp-b", "sp-c"].iter().enumerate() {
        let mut b = h.bead(id, "closed", &[]);
        b.priority = i as i64;
        h.beads.rows.borrow_mut().insert(id.to_string(), b);
        h.git.add(&format!("spira/{id}"), &format!("t{i}"));
    }
    let files = Files::new(&h.s.run);
    for _ in 0..4 {
        files.bump_deferred("spira/sp-c", "spira", 1);
    }
    h.run();
    assert_eq!(h.tools.gate_calls.borrow().len(), 1);
    assert!(
        h.logged("landing: budget cut at spira/sp-b — 2600s left, 2 branch(es) deferred in spira")
    );
    assert_eq!(files.cursor_repo().as_deref(), Some("spira"));
    assert!(h.lib.has("ask_budget_deferred spira/sp-c spira 5"));
    assert!(!h.lib.has("ask_budget_deferred spira/sp-b"));
    assert!(!files.deferred_dir().join("spira_sp-a").exists());
}

#[test_id(tuhahih)]
#[test]
fn a_waiting_row_whose_tip_is_on_the_landing_ref_is_settled_with_no_branch_to_walk() {
    let h = H::new(LandMode::QueueLocal);
    h.git
        .shas
        .borrow_mut()
        .insert("local/main".into(), "b00".into());
    h.git
        .ancestors
        .borrow_mut()
        .insert(("t-on".into(), "local/main".into()));
    h.lc.waiting.borrow_mut().extend([
        ("sp-on".to_string(), "t-on".to_string()),
        ("sp-off".to_string(), "t-off".to_string()),
    ]);
    h.run();
    assert_eq!(
        h.lib
            .count("content_on_base sp-on settle-landed:t-on ancestor-of:local/main@b00"),
        1,
        "{:?}",
        h.lib.calls.borrow()
    );
    assert!(
        !h.lib.has("content_on_base sp-off"),
        "a tip off the ref is left waiting: {:?}",
        h.lib.calls.borrow()
    );
}

const NOTHING_TO_LAND: &str = "already contains every change on spira/sp-empty — nothing to land";

fn empty_submit(h: &H) {
    h.bead("sp-empty", "closed", &[]);
    h.git.add("spira/sp-empty", "t9");
    h.git
        .shas
        .borrow_mut()
        .insert("origin/main".into(), "b00".into());
    h.git
        .shas
        .borrow_mut()
        .insert("refs/remotes/origin/main".into(), "b00".into());
    h.git.content.borrow_mut().insert("spira/sp-empty".into());
    h.git.subjects.borrow_mut().insert(
        "spira/sp-empty".into(),
        "sp-empty: record the decision (store-only)".into(),
    );
}

#[test_id(tqdn2va)]
#[test]
fn a_submitted_branch_with_no_tree_diff_is_closed_landed_once_and_said_once() {
    let h = H::new(LandMode::Queue);
    empty_submit(&h);
    h.run();
    h.run();
    assert_eq!(
        h.lib.count("content_on_base sp-empty merge-tree:b00"),
        1,
        "{:?}",
        h.lib.calls.borrow()
    );
    assert_eq!(
        h.lib.count(
            "note sp-empty tip t9, origin/main at b00: no tree diff, closed LANDED by landing-pass"
        ),
        1
    );
    assert!(
        h.mailbox().contains("sp-empty closed LANDED"),
        "{}",
        h.mailbox()
    );
    assert_eq!(
        h.out
            .lines()
            .iter()
            .filter(|l| l.contains(NOTHING_TO_LAND))
            .count(),
        1
    );
    assert!(
        h.tools.gate_calls.borrow().is_empty(),
        "no gate for a branch with no tree diff"
    );
}

#[test_id(tatan5t)]
#[test]
fn a_branch_moved_onto_the_base_after_its_submit_is_not_closed_landed() {
    let h = H::new(LandMode::Queue);
    empty_submit(&h);
    h.bead("sp-empty", "submitted", &[]);
    h.lc.waiting
        .borrow_mut()
        .push(("sp-empty".to_string(), "t-submitted".to_string()));
    h.git
        .ancestors
        .borrow_mut()
        .insert(("t9".into(), "origin/main".into()));
    h.run();
    assert!(
        !h.lib.has("content_on_base sp-empty"),
        "{:?}",
        h.lib.calls.borrow()
    );
    assert!(!h.lib.has("note sp-empty"));
}

#[test_id(twlr6w6)]
#[test]
fn a_refused_content_on_base_is_tried_again_next_pass() {
    let h = H::new(LandMode::Queue);
    empty_submit(&h);
    h.lib.content_refused.set(Some(2));
    h.run();
    h.run();
    assert_eq!(h.lib.count("content_on_base sp-empty"), 2);
    assert_eq!(
        h.out
            .lines()
            .iter()
            .filter(|l| l.contains(NOTHING_TO_LAND))
            .count(),
        1
    );
    assert!(!h.lib.has("note sp-empty"));
    assert!(!h.mailbox().contains("closed LANDED"));
}

#[test_id(tu5bu43)]
#[test]
fn a_new_tip_with_no_tree_diff_is_settled_again() {
    let h = H::new(LandMode::Queue);
    empty_submit(&h);
    h.run();
    h.git
        .refs
        .borrow_mut()
        .retain(|(b, _)| b != "spira/sp-empty");
    h.git.add("spira/sp-empty", "t10");
    h.run();
    assert_eq!(h.lib.count("content_on_base sp-empty"), 2);
    assert_eq!(
        h.out
            .lines()
            .iter()
            .filter(|l| l.contains(NOTHING_TO_LAND))
            .count(),
        2
    );
}

fn stacked_empty_submit(h: &H, subjects: &str) {
    empty_submit(h);
    h.git
        .subjects
        .borrow_mut()
        .insert("spira/sp-empty".into(), subjects.into());
}

#[test_id(tl82ayt)]
#[test]
fn a_stacked_base_only_branch_is_kept_and_not_closed_as_landed() {
    let h = H::new(LandMode::Queue);
    stacked_empty_submit(&h, "stacked base: merge sp-other");
    h.run();
    h.run();
    assert_eq!(h.lib.count("content_on_base sp-empty"), 0);
    assert!(h.git.deleted.borrow().is_empty());
    assert!(
        h.logged("CHECK6 sp-empty: spira/sp-empty (\"\", SUBMITTED, P2)"),
        "{:?}",
        h.out.lines()
    );
    assert!(h.logged("carries no work of its own"));
}

#[test_id(t23jo2s)]
#[test]
fn a_stacked_branch_with_a_commit_naming_the_item_is_closed_landed() {
    let h = H::new(LandMode::Queue);
    stacked_empty_submit(&h, "sp-empty: the work\nstacked base: merge sp-other");
    h.run();
    assert_eq!(h.lib.count("content_on_base sp-empty"), 1);
}

#[test_id(t31tpdh)]
#[test]
fn a_stack_on_merge_alone_is_not_the_items_own_work() {
    let h = H::new(LandMode::Queue);
    stacked_empty_submit(&h, "sp-empty: stack on sp-other at 0123456789ab");
    h.run();
    assert_eq!(h.lib.count("content_on_base sp-empty"), 0);
    assert!(h.logged("carries no work of its own"));
}

#[test_id(thb4fks)]
#[test]
fn a_squash_merged_bead_named_on_the_base_is_closed() {
    let h = H::new(LandMode::Queue);
    empty_submit(&h);
    h.git
        .subjects
        .borrow_mut()
        .insert("spira/sp-empty".into(), "unrelated work".into());
    h.git
        .grep
        .borrow_mut()
        .insert("sp-empty".into(), "c0ffee\tsp-empty: squashed".into());
    h.run();
    assert_eq!(h.lib.count("content_on_base sp-empty"), 1);
}

#[test_id(tw5mtia)]
#[test]
fn commits_that_name_no_bead_are_kept_not_closed() {
    let h = H::new(LandMode::Queue);
    empty_submit(&h);
    h.git
        .subjects
        .borrow_mut()
        .insert("spira/sp-empty".into(), "unrelated work".into());
    h.run();
    assert!(!h.lib.has("content_on_base"));
    assert!(h.logged("none naming the bead"));
}

#[test_id(trpb8mk)]
#[test]
fn every_early_exit_says_why() {
    let h = H::new(LandMode::Queue);
    h.bead("sp-open", "in_progress", &[]);
    h.git.add("spira/sp-open", "t0");
    h.procs.live.borrow_mut().insert("sp-open".into());
    h.bead("sp-idle", "open", &[]);
    h.git.add("spira/sp-idle", "t1");
    let mut other = h.bead("sp-other", "closed", &[]);
    other.repo = "elsewhere".into();
    h.beads.rows.borrow_mut().insert("sp-other".into(), other);
    h.git.add("spira/sp-other", "t2");
    let mut sup = h.bead("sp-sup", "closed", &[]);
    sup.superseded = true;
    h.beads.rows.borrow_mut().insert("sp-sup".into(), sup);
    h.git.add("spira/sp-sup", "t3");
    h.bead("sp-cut", "closed", &["cutover-round"]);
    h.git.add("spira/sp-cut", "t4");
    h.closed("sp-content", "t6");
    h.git.content.borrow_mut().insert("spira/sp-content".into());
    h.run();
    assert!(h.logged(
        "CHECK6 sp-open: spira/sp-open not landed — its bead is WORKING, held by a live dwarf"
    ));
    assert!(h.logged(
        "CHECK6 sp-idle: spira/sp-idle not landed — its bead is READY and no dwarf holds it"
    ));
    assert!(h.logged("CHECK6 sp-other: spira/sp-other is in spira but the bead names repo:elsewhere — not landing it here"));
    assert!(h.logged("CHECK6 sp-sup: spira/sp-sup is superseded"));
    assert!(h.logged(
        "CHECK6 sp-cut: spira/sp-cut is labelled cutover-round — leaving it for the cutover round"
    ));
    assert!(
        h.logged("origin/main already contains every change on spira/sp-content — nothing to land")
    );
    assert!(
        !h.s.run.join("landstate").exists(),
        "the pass recreated the retired landstate ledger (sp-2c1n0)"
    );
    assert!(h.tools.gate_calls.borrow().is_empty());
}

#[test_id(t17zfif)]
#[test]
fn a_live_holder_defers_the_land_of_a_submitted_bead_in_a_push_repository() {
    let h = H::new(LandMode::Push);
    h.closed("sp-held", "t5");
    h.procs.live.borrow_mut().insert("sp-held".into());
    h.run();
    assert!(h.logged("CHECK6 sp-held: a live dwarf still holds spira/sp-held — deferring the land"));
    assert!(h.tools.gate_calls.borrow().is_empty());
    assert!(!h.lib.has("push"), "{:?}", h.lib.calls.borrow());
}

#[test_id(tpxizin)]
#[test]
fn a_branch_gone_mid_pass_is_never_evidence_of_unlanded_work() {
    let h = H::new(LandMode::Queue);
    h.closed("sp-a", "t1");
    let p = h.pass();
    // Enumerated, then removed before the walk reached it.
    let repo = h.repos[0].clone();
    h.git
        .ancestors
        .borrow_mut()
        .insert(("t1".into(), "refs/remotes/origin/main".into()));
    struct Vanishing<'g>(&'g FakeGit, Cell<bool>);
    impl<'g> Git for Vanishing<'g> {
        fn spira_refs(&self, r: &Path) -> Vec<(String, String)> {
            self.0.spira_refs(r)
        }
        fn merged_spira_refs(&self, r: &Path, b: &str) -> HashSet<String> {
            self.0.merged_spira_refs(r, b)
        }
        fn branch_exists(&self, _: &Path, _: &str) -> bool {
            false
        }
        fn rev_parse(&self, r: &Path, v: &str) -> Option<String> {
            self.0.rev_parse(r, v)
        }
        fn is_ancestor(&self, r: &Path, a: &str, b: &str) -> bool {
            self.0.is_ancestor(r, a, b)
        }
        fn content_on_base(&self, r: &Path, b: &str, base: &str) -> bool {
            self.0.content_on_base(r, b, base)
        }
        fn count(&self, r: &Path, x: &str) -> Option<u64> {
            self.0.count(r, x)
        }
        fn fetch(&self, _: &Path, _: &str) {}
        fn tree_ok(&self, _: &Path) -> bool {
            false
        }
        fn tree_add_detached(&self, _: &Path, _: &Path, _: &str) {}
        fn tree_checkout_landing(&self, _: &Path, _: &str) -> bool {
            false
        }
        fn tree_merge(&self, _: &Path, _: &str, _: &str, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn tree_head(&self, _: &Path) -> Option<String> {
            None
        }
        fn tree_reset_hard(&self, _: &Path, _: &str) {}
        fn tree_merge_abort(&self, _: &Path) {}
        fn delete_branch(&self, _: &Path, _: &str) -> bool {
            self.1.set(true);
            false
        }
        fn refs_matching(&self, _: &Path, _: &str) -> Vec<String> {
            vec![]
        }
        fn log_grep(&self, r: &Path, g: &str, refs: &[String]) -> Option<String> {
            self.0.log_grep(r, g, refs)
        }
        fn merged_tree(&self, r: &Path, a: &str, b: &str) -> Option<String> {
            self.0.merged_tree(r, a, b)
        }
        fn merge_base(&self, r: &Path, a: &str, b: &str) -> Option<String> {
            self.0.merge_base(r, a, b)
        }
        fn read_at(&self, r: &Path, rev: &str, p: &str) -> Result<Option<String>, String> {
            self.0.read_at(r, rev, p)
        }
        fn changed_paths(&self, r: &Path, a: &str, b: &str) -> Option<Vec<String>> {
            self.0.changed_paths(r, a, b)
        }
        fn log_subjects(&self, r: &Path, range: &str, paths: &[&str]) -> Option<String> {
            self.0.log_subjects(r, range, paths)
        }
        fn commit_body(&self, r: &Path, sha: &str) -> Option<String> {
            self.0.commit_body(r, sha)
        }
    }
    let v = Vanishing(&h.git, Cell::new(false));
    let p2 = Pass { git: &v, ..p };
    p2.walk_repo(&repo);
    assert!(h.logged("CHECK6 sp-a: spira/sp-a is gone since this pass began and t1 is on origin/main — landed and reaped, not reopening"));
    assert!(!h.lib.has("reopen"));
}

#[test_id(tag2s4q)]
#[test]
fn the_sole_repository_not_being_a_git_checkout_is_an_alert() {
    let mut h = H::new(LandMode::QueueLocal);
    let release = h.dir.join("spira-releases/abc");
    fs::create_dir_all(&release).unwrap();
    h.repos[0].path = release.clone();
    h.run();
    assert!(h.logged(&format!(
        "CHECK6 spira: {} is not a git checkout — skipped",
        release.display()
    )));
    assert!(h
        .lib
        .has(&format!("ask_repo_unreadable spira {}", release.display())));
}

#[test_id(ty2h58c)]
#[test]
fn a_checkout_among_several_repositories_skipped_is_not_an_alert() {
    let mut h = H::new(LandMode::QueueLocal);
    let release = h.dir.join("spira-releases/abc");
    fs::create_dir_all(&release).unwrap();
    let mut other = h.repos[0].clone();
    other.name = "other".into();
    other.path = release;
    h.repos.push(other);
    h.run();
    assert!(!h.lib.has("ask_repo_unreadable"));
}

#[test_id(txp4dij)]
#[test]
fn the_pass_runs_no_queue_step_and_the_skew_refresh_stays() {
    let h = H::new(LandMode::QueueLocal);
    h.closed("sp-a", "t1");
    h.run();
    assert!(
        !h.out
            .lines()
            .iter()
            .any(|l| l.starts_with("queue early:") || l.starts_with("queue late:")),
        "{:?}",
        h.out.lines()
    );
    assert!(
        h.tools.skews.borrow().is_empty(),
        "queue.local's base is local: no skew refresh"
    );

    let h = H::new(LandMode::Queue);
    h.run();
    assert!(
        !h.out
            .lines()
            .iter()
            .any(|l| l.starts_with("queue early:") || l.starts_with("queue late:")),
        "{:?}",
        h.out.lines()
    );
    assert_eq!(
        h.tools.skews.borrow().len(),
        1,
        "queue(forge) refreshes the checkout"
    );
}

/// With a branch and with none: the pass has fetched the remote itself before it tells skew not to.
#[test_id(tm19kh8)]
#[test]
fn a_forge_queue_pass_fetches_once_and_refreshes_with_no_fetch() {
    for branch in [false, true] {
        let h = H::new(LandMode::Queue);
        if branch {
            empty_submit(&h);
        }
        h.run();
        let path = h.repos[0].path.clone();
        assert_eq!(
            *h.tools.skews.borrow(),
            [(path.clone(), vec!["--no-fetch".to_string()])],
            "branch={branch}"
        );
        assert_eq!(asked(&h, "fetch"), ["origin"], "branch={branch}");
    }
}

#[test_id(tc1accu)]
#[test]
fn a_settled_branch_costs_no_git_call_and_the_walk_line_counts_it() {
    let h = H::new(LandMode::Queue);
    empty_submit(&h);
    h.git.merged.borrow_mut().insert("spira/sp-empty".into());
    h.run();
    assert!(Files::new(&h.s.run).content_settled("spira/sp-empty", "t9"));
    h.git.calls.borrow_mut().clear();
    h.run();
    assert!(
        !h.git.called("", "spira/sp-empty"),
        "{:?}",
        h.git.calls.borrow()
    );
    assert!(
        h.logged("landing: walk complete — 1 branch(es), 1 settled from memory"),
        "{:?}",
        h.out.lines()
    );
}

#[test_id(ta6knos)]
#[test]
fn a_merged_unsettled_branch_of_a_terminal_bead_settles_from_the_merged_read() {
    let h = H::new(LandMode::Queue);
    h.bead("sp-l", "DONE", &[]);
    h.git.add("spira/sp-l", "t5");
    h.git.merged.borrow_mut().insert("spira/sp-l".into());
    h.git.content.borrow_mut().insert("spira/sp-l".into());
    h.run();
    assert!(Files::new(&h.s.run).content_settled("spira/sp-l", "t5"));
    assert!(
        !h.git.called("content_on_base", "spira/sp-l") && !h.git.called("rev_parse", "spira/sp-l"),
        "{:?}",
        h.git.calls.borrow()
    );
}

#[test_id(t4x817d)]
#[test]
fn a_merged_branch_of_a_landed_bead_is_reaped_in_the_pass_and_sends_no_content_on_base() {
    let h = H::new(LandMode::Queue);
    h.bead("sp-l", "LANDED", &[]);
    h.git.add("spira/sp-l", "t5");
    h.git.merged.borrow_mut().insert("spira/sp-l".into());
    h.run();
    assert_eq!(
        h.lib
            .count("reap_landed sp-l spira/sp-l LANDED; content on origin/main"),
        1,
        "{:?}",
        h.lib.calls.borrow()
    );
    assert_eq!(
        h.lib.count("content_on_base sp-l"),
        0,
        "{:?}",
        h.lib.calls.borrow()
    );
    assert!(
        h.logged("CHECK6 sp-l: spira/sp-l is LANDED and on origin/main — reaped"),
        "{:?}",
        h.out.lines()
    );
    assert_eq!(h.mailbox(), "", "a reap is not a movement");
    h.git.refs.borrow_mut().clear();
    assert!(
        h.logged("landing: walk complete — 1 branch(es)"),
        "{:?}",
        h.out.lines()
    );
    h.run();
    assert!(
        h.logged("landing: walk complete — 0 branch(es)"),
        "{:?}",
        h.out.lines()
    );
    assert_eq!(h.lib.count("reap_landed"), 1, "{:?}", h.lib.calls.borrow());
}

#[test_id(tkk31qz)]
#[test]
fn a_landed_branch_whose_content_is_on_the_base_unmerged_is_reaped_even_when_settled_before() {
    let h = H::new(LandMode::Queue);
    h.bead("sp-l", "LANDED", &[]);
    h.git.add("spira/sp-l", "t5");
    h.git.content.borrow_mut().insert("spira/sp-l".into());
    Files::new(&h.s.run).settle_content("spira/sp-l", "t5");
    h.run();
    assert_eq!(
        h.lib.count("reap_landed sp-l spira/sp-l"),
        1,
        "{:?}",
        h.lib.calls.borrow()
    );
}

#[test_id(tkvlxw9)]
#[test]
fn a_landed_branch_off_the_base_is_not_reaped() {
    let h = H::new(LandMode::Queue);
    h.bead("sp-l", "LANDED", &[]);
    h.git.add("spira/sp-l", "t5");
    h.run();
    assert!(!h.lib.has("reap_landed"), "{:?}", h.lib.calls.borrow());
    assert!(
        h.logged("spira/sp-l is LANDED — the batcher's now"),
        "{:?}",
        h.out.lines()
    );
}

#[test_id(tk7v29q)]
#[test]
fn a_landed_branch_whose_reap_is_refused_is_left_for_the_hel_and_settles_as_before() {
    let h = H::new(LandMode::Queue);
    h.bead("sp-l", "LANDED", &[]);
    h.git.add("spira/sp-l", "t5");
    h.git.merged.borrow_mut().insert("spira/sp-l".into());
    h.git.content.borrow_mut().insert("spira/sp-l".into());
    *h.lib.reap_refused.borrow_mut() = Some("held".into());
    h.run();
    assert!(
        h.logged("CHECK6 sp-l: spira/sp-l is LANDED — not reaped (held), left for the Hel"),
        "{:?}",
        h.out.lines()
    );
    assert!(Files::new(&h.s.run).content_settled("spira/sp-l", "t5"));
    assert!(
        !h.git.called("content_on_base", "spira/sp-l") && !h.git.called("rev_parse", "spira/sp-l"),
        "{:?}",
        h.git.calls.borrow()
    );
    assert_eq!(
        h.lib.count("content_on_base sp-l"),
        0,
        "{:?}",
        h.lib.calls.borrow()
    );
}

#[test_id(tvcyfft)]
#[test]
fn a_terminal_bead_off_the_base_costs_no_content_read_in_a_queued_repository() {
    let h = H::new(LandMode::Queue);
    h.bead("sp-d", "DROPPED", &[]);
    h.git.add("spira/sp-d", "t6");
    h.run();
    assert!(
        h.logged("spira/sp-d is DROPPED — the batcher's now, not certified again"),
        "{:?}",
        h.out.lines()
    );
    assert!(
        !h.git.called("content_on_base", "spira/sp-d"),
        "{:?}",
        h.git.calls.borrow()
    );
}

#[test_id(tjukq5l)]
#[test]
fn one_pass_makes_one_lifecycle_list_read_for_reachability_and_the_settle_sweep() {
    let h = H::new(LandMode::QueueLocal);
    h.git
        .shas
        .borrow_mut()
        .insert("local/main".into(), "b00".into());
    h.lc.waiting
        .borrow_mut()
        .push(("sp-w".to_string(), "tw".to_string()));
    h.bead("sp-a", "SUBMITTED", &[]);
    h.git.add("spira/sp-a", "t1");
    h.run();
    assert_eq!(h.lc.probes.get(), 1, "the pass reads the waiting rows once");
}

#[test_id(ti5e1gh)]
#[test]
fn a_waiting_row_at_a_merged_branch_tip_is_settled_without_an_ancestry_fork() {
    let h = H::new(LandMode::QueueLocal);
    h.git
        .shas
        .borrow_mut()
        .insert("local/main".into(), "b00".into());
    h.git.add("spira/sp-w", "tw");
    h.git.merged.borrow_mut().insert("spira/sp-w".into());
    h.lc.waiting
        .borrow_mut()
        .push(("sp-w".to_string(), "tw".to_string()));
    h.run();
    assert_eq!(
        h.lib
            .count("content_on_base sp-w settle-landed:tw ancestor-of:local/main@b00"),
        1,
        "{:?}",
        h.lib.calls.borrow()
    );
    assert!(
        !h.git.called("is_ancestor", "tw"),
        "{:?}",
        h.git.calls.borrow()
    );
}

#[test_id(t70kr8z)]
#[test]
fn the_walk_starts_at_the_cursor() {
    let mut h = H::new(LandMode::Queue);
    let a = repo_row(&h.dir, "alpha", LandMode::Queue);
    let b = repo_row(&h.dir, "beta", LandMode::Queue);
    h.repos = vec![h.repos[0].clone(), a, b];
    Files::new(&h.s.run).set_cursor("beta");
    let names: Vec<String> = h.pass().rotated().iter().map(|r| r.name.clone()).collect();
    assert_eq!(names, vec!["beta", "spira", "alpha"]);
    Files::new(&h.s.run).set_cursor("gone");
    let names: Vec<String> = h.pass().rotated().iter().map(|r| r.name.clone()).collect();
    assert_eq!(names, vec!["spira", "alpha", "beta"]);
}

#[test_id(twsljsj)]
#[test]
fn express_branches_are_announced_and_certified_before_the_rest() {
    let h = H::new(LandMode::Queue);
    let mut a = h.bead("sp-a", "closed", &[]);
    a.priority = 0;
    h.beads.rows.borrow_mut().insert("sp-a".into(), a);
    h.git.add("spira/sp-a", "t1");
    h.bead("sp-x", "closed", &["express"]);
    h.git.add("spira/sp-x", "t2");
    h.run();
    assert!(h.logged("CHECK6 spira: express branch(es) certified first: spira/sp-x"));
    let gated: Vec<String> = h
        .tools
        .gate_calls
        .borrow()
        .iter()
        .map(|g| g.0.clone())
        .collect();
    assert_eq!(gated, vec!["spira/sp-x", "spira/sp-a"]);
}

#[test_id(tlqmhq5)]
#[test]
fn a_pr_repository_is_counted_and_left_to_the_pr_pass() {
    let h = H::new(LandMode::Pr);
    h.closed("sp-a", "t1");
    h.run();
    assert_eq!(h.out.branches(), 1);
    assert!(h.tools.gate_calls.borrow().is_empty());
}

// ──────────────────────────────────────────────────────────────────────────────
// The prune (§5)
// ──────────────────────────────────────────────────────────────────────────────

// ──────────────────────────────────────────────────────────────────────────────
// push and hold (§4.3, §4.5)
// ──────────────────────────────────────────────────────────────────────────────

#[test_id(thrrkx5)]
#[test]
fn a_clean_sweep_rebase_carries_a_certified_verdict_to_the_new_tip() {
    let h = H::new(LandMode::Push);
    h.git.tree.set(true);
    for (i, id) in ["sp-b", "sp-c", "sp-d"].iter().enumerate() {
        let mut b = h.bead(id, "closed", &[]);
        b.priority = i as i64;
        h.beads.rows.borrow_mut().insert(id.to_string(), b);
        h.git.add(&format!("spira/{id}"), &format!("t{i}"));
    }
    let nv = "gate: VERDICT=NO_VERDICT reason=lock branch=b repo=spira suite=-\n";
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-b".into(), (75, nv.into()));
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-c".into(), (75, nv.into()));
    h.run();
}

#[test_id(tn643v5)]
#[test]
fn a_maintenance_freeze_holds_the_push_walk() {
    let mut h = H::new(LandMode::Push);
    h.s.batcher_enable = false;
    h.git.tree.set(true);
    let b = h.bead("sp-b", "closed", &[]);
    h.beads.rows.borrow_mut().insert("sp-b".into(), b);
    h.git.add("spira/sp-b", "t0");
    h.run();
    assert!(!h.mailbox().contains("landed"), "{}", h.mailbox());
    assert!(
        h.out.lines().join("\n").contains("SPIRA_BATCHER_ENABLE=0"),
        "{:?}",
        h.out.lines()
    );
}

#[test_id(t8fhsjw)]
#[test]
fn push_lands_records_first_and_closes_and_rebases_survivors_once_per_pass() {
    let h = H::new(LandMode::Push);
    h.git.tree.set(true);
    // B and C are judged but get no verdict; D and E land after them.
    for (i, id) in ["sp-b", "sp-c", "sp-d", "sp-e"].iter().enumerate() {
        let mut b = h.bead(id, "closed", &[]);
        b.priority = i as i64;
        h.beads.rows.borrow_mut().insert(id.to_string(), b);
        h.git.add(&format!("spira/{id}"), &format!("t{i}"));
    }
    let nv = "gate: VERDICT=NO_VERDICT reason=lock branch=b repo=spira suite=-\n";
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-b".into(), (75, nv.into()));
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-c".into(), (75, nv.into()));
    h.run();
    assert!(
        h.mailbox().contains("landed spira/sp-d\n") && h.mailbox().contains("landed spira/sp-e\n")
    );
    assert_eq!(h.lib.count("push origin landing:main"), 2);
    // sp-4hs0i: each survivor is replayed once after the walk, not once per landing.
    assert_eq!(
        h.lib.count("rebase spira/sp-b "),
        2,
        "once in the walk, once in the sweep"
    );
    assert_eq!(h.lib.count("rebase spira/sp-c "), 2);
    assert!(h.logged("landing: pass complete — 4 branch(es) seen, 2 movement(s), 2 survivor(s) rebased after a landing, 0 conflicted"));
    assert_eq!(h.tools.skews.borrow().len(), 1);
}

#[test_id(tj6xfxl)]
#[test]
fn a_push_landing_makes_no_closeout_call_and_the_pass_scans_no_github_issues() {
    let h = H::new(LandMode::Push);
    h.git.tree.set(true);
    h.closed("sp-a", "t1");
    h.run();
    assert!(h.lib.has("close_on_land sp-a"), "the bead did land");
    assert!(
        !h.lib.has("closeout"),
        "the store enqueues the closeout in the landing's own transition"
    );
}

#[cfg(feature = "integration")]
#[test_id(t7eeooj)]
#[test]
fn a_push_landing_publishes_the_base_refs_old_and_new_commit_retained() {
    let broker = testkit::broker::Broker::up();
    let mut h = H::new(LandMode::Push);
    h.refs = refs_on(broker.socket());
    h.git.tree.set(true);
    h.git
        .shas
        .borrow_mut()
        .insert("refs/remotes/origin/main".into(), "base0".into());
    h.closed("sp-a", "t1");
    h.run();
    assert!(
        h.lib.has("close_on_land sp-a"),
        "the bead did land: {:?}",
        h.lib.calls.borrow()
    );
    h.refs = spira_pub::refs::RefBus::off();
    assert_eq!(
        retained_base(&broker),
        [
            serde_json::json!({"repo": "spira", "ref": "refs/remotes/origin/main", "old": "base0", "new": "head1"})
        ]
    );
}

#[cfg(feature = "integration")]
#[test_id(tnivzl3)]
#[test]
fn a_pass_that_lifts_a_branchs_no_verdict_streak_publishes_it_empty() {
    let broker = testkit::broker::Broker::up();
    let mut h = H::new(LandMode::Push);
    h.bus = spira_pub::report::Bus::At(broker.socket().to_path_buf());
    h.git.tree.set(true);
    h.closed("sp-a", "t1");
    fs::create_dir_all(h.s.run.join("noverdict")).unwrap();
    fs::write(h.s.run.join("noverdict/spira-sp-a-conflict"), "2").unwrap();
    testkit::broker::retain(
        broker.socket(),
        &[("gate/spira/sp-a/noverdict".into(), "{}".into())],
    );
    assert_eq!(
        broker.retained("gate/+/+/noverdict").len(),
        1,
        "positive control"
    );

    h.run();

    assert!(!h.s.run.join("noverdict/spira-sp-a-conflict").exists());
    assert_eq!(broker.retained("gate/+/+/noverdict"), []);
}

#[cfg(feature = "integration")]
#[test_id(tm98v4x)]
#[test]
fn a_fetch_that_brings_a_forge_merge_publishes_the_base_ref_retained() {
    let broker = testkit::broker::Broker::up();
    let mut h = H::new(LandMode::Push);
    h.refs = refs_on(broker.socket());
    h.git.tree.set(true);
    h.git
        .shas
        .borrow_mut()
        .insert("refs/remotes/origin/main".into(), "base0".into());
    *h.git.arrives.borrow_mut() = Some(("refs/remotes/origin/main".into(), "merged1".into()));
    h.closed("sp-a", "t1");
    h.lib.rebase_fail.borrow_mut().insert(
        "spira/sp-a".into(),
        Rebase {
            ok: false,
            failure: "conflict".into(),
            conflicts: "f".into(),
            ..Default::default()
        },
    );
    h.run();
    h.refs = spira_pub::refs::RefBus::off();
    assert_eq!(
        retained_base(&broker),
        [
            serde_json::json!({"repo": "spira", "ref": "refs/remotes/origin/main", "old": "base0", "new": "merged1"})
        ]
    );
}

#[cfg(feature = "integration")]
pub(crate) fn refs_on(socket: &Path) -> spira_pub::refs::RefBus {
    spira_pub::refs::RefBus::on_socket(socket, "landing-refs")
}

#[cfg(feature = "integration")]
fn retained_base(broker: &testkit::broker::Broker) -> Vec<serde_json::Value> {
    broker
        .retained("ref/spira/refs/remotes/origin/main")
        .iter()
        .map(|(_, p)| serde_json::from_str(p).unwrap())
        .collect()
}

#[cfg(feature = "integration")]
#[test_id(tkb8iqb)]
#[test]
fn a_rebase_that_moves_the_branch_publishes_it_retained() {
    let broker = testkit::broker::Broker::up();
    let mut h = H::new(LandMode::Push);
    h.refs = refs_on(broker.socket());
    h.git.tree.set(true);
    h.closed("sp-a", "t1");
    // Popped from the end: where the branch stood before the rebase, then after.
    h.git.successive.borrow_mut().insert(
        "refs/heads/spira/sp-a".into(),
        vec!["t2".into(), "t1".into()],
    );
    h.run();
    h.refs = spira_pub::refs::RefBus::off();
    let held: Vec<serde_json::Value> = broker
        .retained("ref/spira/refs/heads/spira/sp-a")
        .iter()
        .map(|(_, p)| serde_json::from_str(p).unwrap())
        .collect();
    assert_eq!(
        held,
        [
            serde_json::json!({"repo": "spira", "ref": "refs/heads/spira/sp-a", "old": "t1", "new": "t2"})
        ]
    );
}

#[test_id(tlzvycg)]
#[test]
fn escalation_at_the_threshold_still_reopens_and_asks() {
    let h = H::new(LandMode::Push);
    h.git.tree.set(true);
    h.closed("sp-a", "t1");
    h.lib.rebase_fail.borrow_mut().insert(
        "spira/sp-a".into(),
        Rebase {
            ok: false,
            failure: "conflict".into(),
            conflicts: "f".into(),
            ..Default::default()
        },
    );
    h.lib.requeues.set(3);
    h.run();
    assert!(h.lib.has("reopen sp-a rebase-conflict"));
    assert!(h.lib.has("ask_rebase_loop sp-a spira/sp-a spira 3 f"));
    assert!(h
        .mailbox()
        .contains("escalated sp-a — rebase conflict x3 on spira/sp-a"));
}

#[test_id(tu42img)]
#[test]
fn a_rebase_that_could_not_be_attempted_charges_nobody() {
    let h = H::new(LandMode::Push);
    h.closed("sp-a", "t1");
    h.lib.rebase_fail.borrow_mut().insert(
        "spira/sp-a".into(),
        Rebase {
            ok: false,
            failure: "rebase-refused".into(),
            refused_reason: "dirty".into(),
            ..Default::default()
        },
    );
    h.run();
    assert!(h.lib.has("ask_rebase_refused sp-a dirty"));
    assert!(!h.lib.has("reopen") && !h.lib.has("bump_requeue"));
}

// covers: UC-safety-fences-32
#[test_id(t2xbq0d)]
#[test]
fn confinement_is_asked_before_the_gate() {
    let h = H::new(LandMode::Push);
    h.git.tree.set(true);
    h.closed("sp-a", "t1");
    h.closed("sp-b", "t2");
    h.tools
        .confine
        .borrow_mut()
        .insert("sp-a".into(), (1, "spike touched src/x.rs\nmore".into()));
    h.tools
        .confine
        .borrow_mut()
        .insert("sp-b".into(), (3, "library failed to load".into()));
    h.run();
    assert!(h
        .lib
        .has("reopen sp-a confine-fail Reopened by sentinel: spike touched src/x.rs\nmore"));
    assert!(
        h.logged("CHECK6 sp-b: spira/sp-b — confine.sh could not evaluate: library failed to load")
    );
    assert_eq!(h.git.head.get(), 0, "a refused spike is never merged");
    assert!(
        h.git.deleted.borrow().is_empty(),
        "and its branch is kept as the evidence"
    );
    assert!(h.tools.gate_calls.borrow().is_empty());
}

#[test_id(twuu1k2)]
#[test]
fn a_push_blocked_for_a_reason_other_than_a_race_leaves_the_bead_closed() {
    let h = H::new(LandMode::Push);
    h.git.tree.set(true);
    h.closed("sp-a", "t1");
    *h.lib.push_err.borrow_mut() = Some("remote: Permission denied\nfatal".into());
    h.run();
    assert!(h.logged("landing: push failed for spira/sp-a: remote: Permission denied"));
    assert!(h.logged("landing: spira/sp-a merges clean but push failed — leaving closed"));
}

#[test_id(t4gyjq2)]
#[test]
fn a_merge_conflict_on_already_landed_work_does_not_reopen() {
    let h = H::new(LandMode::Push);
    h.git.tree.set(true);
    h.closed("sp-a", "t1");
    h.git
        .merge_conflict
        .borrow_mut()
        .insert("spira/sp-a".into());
    h.git
        .ancestors
        .borrow_mut()
        .insert(("spira/sp-a".into(), "refs/remotes/origin/main".into()));
    h.run();
    assert!(h.logged("introduces nothing new to origin/main (ancestor=yes"));
    assert!(!h.lib.has("reopen"));

    let h = H::new(LandMode::Push);
    h.git.tree.set(true);
    h.closed("sp-a", "t1");
    h.git
        .merge_conflict
        .borrow_mut()
        .insert("spira/sp-a".into());
    h.run();
    assert!(h.lib.has("reopen sp-a rebase-conflict Reopened by sentinel: branch spira/sp-a conflicts with origin/main. The branch carries 2 commit(s)"));
}

#[test_id(tkd244o)]
#[test]
fn hold_gates_notes_and_does_not_advance_the_base() {
    let h = H::new(LandMode::Hold);
    h.closed("sp-a", "t1");
    h.run();
    assert!(h.lib.has("note sp-a Gated and held: spira/sp-a passed spira's landing gate. Spira does not advance spira's main."));
    assert!(!h.lib.has("push"));
    assert!(h.mailbox().is_empty(), "a held branch is not a movement");
}

// ──────────────────────────────────────────────────────────────────────────────
// halt / sweep-red
// ──────────────────────────────────────────────────────────────────────────────

struct FakeHalt {
    alive: RefCell<HashSet<String>>,
    ignores_term: bool,
    signals: RefCell<Vec<(String, i32)>>,
    live_containers: Vec<String>,
    listing_fails: bool,
    torn: RefCell<Vec<String>>,
    /// Each repo's `queue batch show` answer; a repo not named has no batch open.
    shown: Vec<(String, Result<String, String>)>,
}

impl HaltPorts for FakeHalt {
    fn pid_alive(&self, pid: &str) -> bool {
        self.alive.borrow().contains(pid)
    }
    fn signal(&self, pid: &str, sig: i32) {
        self.signals.borrow_mut().push((pid.into(), sig));
        if sig == libc::SIGKILL || !self.ignores_term {
            self.alive.borrow_mut().remove(pid);
        }
    }
    fn sleep1(&self) {}
    fn now(&self) -> u64 {
        1100
    }
    fn running_containers(&self) -> Result<Vec<String>, String> {
        if self.listing_fails {
            Err("backend down".to_string())
        } else {
            Ok(self.live_containers.clone())
        }
    }
    fn teardown(&self, name: &str) -> bool {
        self.torn.borrow_mut().push(name.into());
        true
    }
    fn batch_show(&self, repo: &str) -> Result<String, String> {
        self.shown
            .iter()
            .find(|(r, _)| r == repo)
            .map_or(Ok(String::new()), |(_, s)| s.clone())
    }
}

fn halt_setup(ignores_term: bool) -> (crate::testutil::TmpDir, FakeHalt) {
    let dir = tmpdir("halt");
    let f = Files::new(&dir);
    f.write_run(&halt::run_record_for_tests(
        "777",
        "1000",
        "spira",
        "spira/sp-a",
        "gate",
    ));
    fs::write(f.containers(), "c1\nc2\n").unwrap();
    let h = FakeHalt {
        alive: RefCell::new(["777".to_string()].into_iter().collect()),
        ignores_term,
        signals: RefCell::new(vec![]),
        live_containers: vec!["c2".into()],
        listing_fails: false,
        torn: RefCell::new(vec![]),
        shown: vec![],
    };
    (dir, h)
}

// covers: UC-landing-merge-queue-24
#[test_id(tzm6fn8)]
#[test]
fn halt_dry_run_reports_and_touches_nothing() {
    let (dir, ports) = halt_setup(false);
    let cx = HaltCtx {
        files: Files::new(&dir),
        grace: 3,
        self_pid: 1,
        repos: None,
        refs: &spira_pub::refs::RefBus::off(),
    };
    let (rc, out, _) = halt::halt(
        &cx,
        &HaltArgs {
            reason: String::new(),
            dry_run: true,
        },
        &ports,
        &FakeGit::default(),
    );
    assert_eq!(rc, 0);
    assert_eq!(
        out[0],
        "landing: pass running — pid=777 elapsed=100s repo=spira branch=spira/sp-a phase=gate"
    );
    assert_eq!(
        out[1..],
        [
            "landing: would tear down container c1",
            "landing: would tear down container c2"
        ]
    );
    assert!(ports.signals.borrow().is_empty());
    assert!(dir.join("landing.run").exists());
    ports.alive.borrow_mut().clear();
    let (rc, out, _) = halt::halt(
        &cx,
        &HaltArgs {
            reason: String::new(),
            dry_run: true,
        },
        &ports,
        &FakeGit::default(),
    );
    assert_eq!((rc, out[0].as_str()), (1, "landing: no pass running"));
}

// covers: UC-landing-merge-queue-24
#[test_id(toiq9kd)]
#[test]
fn halt_terms_then_kills_records_why_and_tears_down_only_live_containers() {
    let (dir, mut ports) = halt_setup(true);
    let mut repo = repo_row(&dir, "spira", LandMode::Queue);
    repo.path = dir.join("spira");
    let repos = vec![repo];
    ports.shown = vec![(
        "spira".into(),
        Ok("batch_id=spira-1\nforge.phase=armed\npr=1\nbranch=spira/queue/open1\n".into()),
    )];
    let git = FakeGit::default();
    git.matching.borrow_mut().insert(
        "refs/heads/spira/queue/*".into(),
        vec![
            "spira/queue/open1".into(),
            "spira/queue/old".into(),
            "spira/queue/pushed".into(),
        ],
    );
    git.matching.borrow_mut().insert(
        "refs/remotes/*/spira/queue/pushed".into(),
        vec!["origin/spira/queue/pushed".into()],
    );
    let cx = HaltCtx {
        files: Files::new(&dir),
        grace: 3,
        self_pid: 1,
        repos: Some(&repos),
        refs: &spira_pub::refs::RefBus::off(),
    };
    let (rc, out, _) = halt::halt(
        &cx,
        &HaltArgs {
            reason: "operator\nsaid so".into(),
            dry_run: false,
        },
        &ports,
        &git,
    );
    assert_eq!(rc, 0);
    assert_eq!(
        *ports.signals.borrow(),
        vec![
            ("777".to_string(), libc::SIGTERM),
            ("777".to_string(), libc::SIGKILL)
        ]
    );
    assert!(out
        .iter()
        .any(|l| l == "landing: pass did not stop after 3s — sending SIGKILL"));
    assert_eq!(*ports.torn.borrow(), vec!["c2"]);
    assert_eq!(*git.deleted.borrow(), vec!["spira/queue/old"]);
    let rec = fs::read_to_string(dir.join("landing.interrupted")).unwrap();
    assert!(
        rec.contains("reason=operator said so\n")
            && rec.contains("phase=gate\n")
            && rec.contains("elapsed=100s\n")
    );
    assert!(!dir.join("landing.run").exists() && !dir.join("landing.containers").exists());
    assert_eq!(
        out.last().unwrap(),
        "landing: halted — interrupted at phase=gate in spira (100s)"
    );
}

// covers: UC-landing-merge-queue-24
#[test_id(tkqc17d)]
#[test]
fn halt_tears_down_every_recorded_container_when_the_backend_cannot_list_the_running_ones() {
    let (dir, mut ports) = halt_setup(false);
    ports.listing_fails = true;
    let cx = HaltCtx {
        files: Files::new(&dir),
        grace: 3,
        self_pid: 1,
        repos: None,
        refs: &spira_pub::refs::RefBus::off(),
    };
    let (rc, out, _) = halt::halt(
        &cx,
        &HaltArgs {
            reason: "operator".into(),
            dry_run: false,
        },
        &ports,
        &FakeGit::default(),
    );
    assert_eq!(rc, 0);
    assert_eq!(*ports.torn.borrow(), vec!["c1", "c2"]);
    assert!(
        out.iter()
            .any(|l| l.contains("cannot list running containers") && l.contains("backend down")),
        "{out:?}"
    );
}

// covers: UC-landing-merge-queue-24
#[test_id(tii6gt9)]
#[test]
fn halt_keeps_every_batch_branch_of_a_repo_whose_open_batch_the_queue_cannot_show() {
    let (dir, mut ports) = halt_setup(false);
    let mut repo = repo_row(&dir, "spira", LandMode::Queue);
    repo.path = dir.join("spira");
    let repos = vec![repo];
    ports.shown = vec![("spira".into(), Err("queue batch show exited 1".into()))];
    let git = FakeGit::default();
    git.matching.borrow_mut().insert(
        "refs/heads/spira/queue/*".into(),
        vec!["spira/queue/open1".into(), "spira/queue/old".into()],
    );
    let cx = HaltCtx {
        files: Files::new(&dir),
        grace: 3,
        self_pid: 1,
        repos: Some(&repos),
        refs: &spira_pub::refs::RefBus::off(),
    };
    let (rc, out, _) = halt::halt(
        &cx,
        &HaltArgs {
            reason: "x".into(),
            dry_run: false,
        },
        &ports,
        &git,
    );
    assert_eq!(rc, 0);
    assert!(
        git.deleted.borrow().is_empty(),
        "cannot tell is not no batch"
    );
    assert!(
        out.iter()
            .any(|l| l.contains("cannot tell spira's open batch (queue batch show exited 1)")),
        "{out:?}"
    );
}

// covers: UC-landing-merge-queue-24
#[test_id(twrhc19)]
#[test]
fn halt_refuses_when_no_pass_is_running_or_the_record_is_our_own_pid() {
    let (dir, ports) = halt_setup(false);
    let cx = HaltCtx {
        files: Files::new(&dir),
        grace: 3,
        self_pid: 777,
        repos: None,
        refs: &spira_pub::refs::RefBus::off(),
    };
    let (rc, _, err) = halt::halt(
        &cx,
        &HaltArgs {
            reason: String::new(),
            dry_run: false,
        },
        &ports,
        &FakeGit::default(),
    );
    assert_eq!(
        (rc, err[0].as_str()),
        (1, "landing: no pass running — nothing to halt")
    );
}

// ──────────────────────────────────────────────────────────────────────────────
// The pr pass (kept behaviour, §8 D1–D2)
// ──────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct FakePr {
    delivered: RefCell<Vec<String>>,
    fail: RefCell<Option<String>>,
}
impl PrTools for FakePr {
    fn deliver_by_content(&self, _repo: &Path, id: &str, sha: &str) -> Result<(), String> {
        self.delivered.borrow_mut().push(format!("{id} {sha}"));
        match self.fail.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

#[test_id(txr2z0d)]
#[test]
fn the_pr_pass_hands_done_branches_to_pr_branch_and_proves_content_landings() {
    let h = H::new(LandMode::Pr);
    h.closed("sp-done", "t1");
    h.bead("sp-sub", "closed", &["spira-submitted"]);
    h.git.add("spira/sp-sub", "t2");
    h.closed("sp-merged", "t3");
    h.git.content.borrow_mut().insert("spira/sp-merged".into());
    h.git
        .shas
        .borrow_mut()
        .insert("refs/remotes/origin/main".into(), "M".into());
    h.bead("sp-wip", "in_progress", &[]);
    h.git.add("spira/sp-wip", "t4");
    // sp-done and sp-sub each rebase clean (FakeLib's default), confine clean (FakeTools'
    // default) and land_pr opens a fresh PR — forge_pr_create answers a PR number so land_pr
    // succeeds for both.
    h.tools.forge_pr_create_n.set(Some(1));
    let tools = FakePr::default();
    let files = Files::new(&h.s.run);
    let p = PrPass {
        s: &h.s,
        lc: &h.lc,
        repos: &h.repos,
        beads: &h.beads,
        git: &h.git,
        lib: &h.lib,
        land_tools: &h.tools,
        procs: &h.procs,
        tools: &tools,
        files: &files,
        out: &h.out,
        refs: &h.refs,
        loud: Default::default(),
    };
    let (seen, acted) = p.run();
    assert_eq!((seen, acted), (4, 2));
    // sp-merged is the content-landed fast path (never reaches pr_branch); sp-wip is not
    // closed (never reaches it either). sp-done and sp-sub both reach pr_branch's rebase.
    assert!(h.lib.has("rebase spira/sp-done"));
    assert!(
        h.lib.has("rebase spira/sp-sub"),
        "submitted reads as done, so it is walked too"
    );
    assert!(h.logged("landing-pass spira: sp-wip not landed — its bead is WORKING"));
}

#[test_id(tfu9qr6)]
#[test]
fn the_pr_pass_records_a_merged_pr_whose_bead_never_left_the_builder() {
    let h = H::new(LandMode::Pr);
    h.bead("sp-lost", "in_progress", &[]);
    h.git.add("spira/sp-lost", "t1");
    h.git
        .shas
        .borrow_mut()
        .insert("refs/remotes/origin/main".into(), "M".into());
    h.tools
        .forge_pr_state
        .borrow_mut()
        .insert("spira/sp-lost".into(), "merged".into());
    let tools = FakePr::default();
    let files = Files::new(&h.s.run);
    let p = PrPass {
        s: &h.s,
        lc: &h.lc,
        repos: &h.repos,
        beads: &h.beads,
        git: &h.git,
        lib: &h.lib,
        land_tools: &h.tools,
        procs: &h.procs,
        tools: &tools,
        files: &files,
        out: &h.out,
        refs: &h.refs,
        loud: Default::default(),
    };
    p.run();
    assert!(
        h.lib.has("deliver_pr_merged sp-lost spira/sp-lost M"),
        "{:?}",
        h.lib.calls.borrow()
    );
    assert!(
        !h.lib.has("rebase"),
        "a merged PR is recorded, never rebased"
    );
}

#[test_id(to6njl5)]
#[test]
fn the_forge_switch_holds_the_pr_walk_and_the_local_switch_does_not() {
    let mut h = H::new(LandMode::Pr);
    h.closed("sp-done", "t1");
    h.tools.forge_pr_create_n.set(Some(1));
    let tools = FakePr::default();
    let files = Files::new(&h.s.run);
    h.s.batcher_forge_enable = false;
    h.s.batcher_enable = false;
    let walk = |h: &H| {
        PrPass {
            s: &h.s,
            lc: &h.lc,
            repos: &h.repos,
            beads: &h.beads,
            git: &h.git,
            lib: &h.lib,
            land_tools: &h.tools,
            procs: &h.procs,
            tools: &tools,
            files: &files,
            out: &h.out,
            refs: &h.refs,
            loud: Default::default(),
        }
        .run()
    };
    assert_eq!(walk(&h), (0, 0));
    assert!(!h.lib.has("rebase"), "{:?}", h.lib.calls.borrow());
    assert!(h.logged("SPIRA_BATCHER_FORGE_ENABLE=0"));
    h.s.batcher_forge_enable = true;
    assert_eq!(
        walk(&h),
        (1, 1),
        "the same branch is walked once the switch is on"
    );
    assert!(h.lib.has("rebase spira/sp-done"));
}

#[test_id(t3nx68b)]
#[test]
fn delivery_rows_accept_a_numeric_version() {
    assert_eq!(
        crate::pr::delivery_of(br#"{"delivery":{"state":"QUEUED","version":3}}"#),
        Some(("QUEUED".into(), "3".into()))
    );
    assert_eq!(
        crate::pr::delivery_of(br#"{"delivery":{"state":"QUEUED","version":"4"}}"#),
        Some(("QUEUED".into(), "4".into()))
    );
    assert_eq!(crate::pr::delivery_of(br#"{"delivery":null}"#), None);
}

// ──────────────────────────────────────────────────────────────────────────────
// Records and parsing
// ──────────────────────────────────────────────────────────────────────────────

// ──────────────────────────────────────────────────────────────────────────────
// Concurrent certification (§8 D14, sp-kg14a)
// ──────────────────────────────────────────────────────────────────────────────

fn h_par(par: usize) -> H {
    let mut h = H::new(LandMode::QueueLocal);
    h.s.certify_par = par;
    h
}

fn starts(h: &H) -> Vec<String> {
    h.tools
        .trace()
        .into_iter()
        .filter_map(|t| t.strip_prefix("start spira/").map(String::from))
        .collect()
}

#[test_id(t8ydqlc)]
#[test]
fn par_n_starts_n_gates_before_any_finishes() {
    let h = h_par(3);
    for (i, id) in ["sp-a", "sp-b", "sp-c", "sp-d", "sp-e"].iter().enumerate() {
        h.closed(id, &format!("t{i}"));
    }
    h.run();
    let t = h.tools.trace();
    assert_eq!(
        &t[..3],
        &["start spira/sp-a", "start spira/sp-b", "start spira/sp-c"],
        "{t:?}"
    );
    assert_eq!(t[3], "done spira/sp-a");
    assert_eq!(h.tools.max_running.get(), 3);
    assert_eq!(starts(&h), vec!["sp-a", "sp-b", "sp-c", "sp-d", "sp-e"]);
    assert!(
        !t.iter().any(|x| x.starts_with("serial")),
        "no serial gate at PAR>1: {t:?}"
    );
    assert!(h.logged("landing: pass complete — 5 branch(es) seen, 5 movement(s)"));
    assert!(
        !h.s.run.join("landing.run").exists()
            || Files::new(&h.s.run)
                .read_run()
                .map(|r| r.phase != "gate")
                .unwrap_or(true)
    );
}

#[test_id(txug2uw)]
#[test]
fn a_base_fix_runs_alone_before_anything_else_starts() {
    let h = h_par(4);
    h.closed("sp-a", "ta");
    h.closed("sp-b", "tb");
    let mut fix = h.bead("sp-fix", "closed", &[]);
    fix.external_ref = Some("basefail:spira:test-x.sh".into());
    fix.priority = 4;
    h.beads.rows.borrow_mut().insert("sp-fix".into(), fix);
    h.git.add("spira/sp-fix", "tf");
    h.run();
    let t = h.tools.trace();
    assert_eq!(
        &t[..3],
        &[
            "start spira/sp-fix",
            "done spira/sp-fix",
            "start spira/sp-a"
        ],
        "{t:?}"
    );
    assert_eq!(starts(&h), vec!["sp-fix", "sp-a", "sp-b"]);
}

#[test_id(tqd2c99)]
#[test]
fn a_base_fix_that_becomes_ready_mid_pass_waits_for_the_walk_to_drain_then_runs_alone() {
    let h = h_par(3);
    for id in ["sp-a", "sp-b", "sp-c", "sp-d"] {
        h.closed(id, id);
    }
    let mut fix = h.bead("sp-fix", "in_progress", &[]);
    fix.external_ref = Some("basefail:spira:test-x.sh".into());
    h.beads.rows.borrow_mut().insert("sp-fix".into(), fix);
    h.git.add("spira/sp-fix", "tf");
    let inj = Injecting {
        t: &h.tools,
        h: &h,
        at_done: 1,
        n: Cell::new(0),
        inject: &|h: &H| {
            h.beads.rows.borrow_mut().get_mut("sp-fix").unwrap().state = "SUBMITTED".into();
        },
    };
    h.pass_with(&inj).run();
    let t = h.tools.trace();
    let fix_start = t.iter().position(|x| x == "start spira/sp-fix").unwrap();
    let fix_done = t.iter().position(|x| x == "done spira/sp-fix").unwrap();
    // everything started before it had finished before it started, nothing started beside it
    assert!(
        t[..fix_start]
            .iter()
            .filter(|x| x.starts_with("start"))
            .count()
            == t[..fix_start]
                .iter()
                .filter(|x| x.starts_with("done"))
                .count(),
        "{t:?}"
    );
    assert_eq!(fix_done, fix_start + 1, "{t:?}");
    assert_eq!(starts(&h), vec!["sp-a", "sp-b", "sp-c", "sp-fix", "sp-d"]);
}

/// Delegates to the fake tools; after the `at_done`-th completion, runs `inject` (a bead
/// submitted while the pass is running).
struct Injecting<'a> {
    t: &'a FakeTools,
    h: &'a H,
    at_done: usize,
    n: Cell<usize>,
    inject: &'a dyn Fn(&H),
}

impl Tools for Injecting<'_> {
    fn deny_list(&self) -> Result<String, String> {
        self.t.deny_list()
    }
    fn lint(&self, tip: &str, repo: &Path) -> (i32, String) {
        self.t.lint(tip, repo)
    }
    fn pressure(&self) -> String {
        self.t.pressure()
    }
    fn image_check(&self, repo: &str, tree: &Path, rev: &str) -> ImageCheck {
        self.t.image_check(repo, tree, rev)
    }
    fn gate(&self, a: &str, b: &str, c: &str, d: &str) -> (i32, String) {
        self.t.gate(a, b, c, d)
    }
    fn gate_start(&self, a: &str, b: &str, c: &str, d: &str) -> u64 {
        self.t.gate_start(a, b, c, d)
    }
    fn gate_wait_any(&self) -> Option<(u64, i32, String)> {
        let r = self.t.gate_wait_any();
        self.n.set(self.n.get() + 1);
        if self.n.get() == self.at_done {
            (self.inject)(self.h);
        }
        r
    }
    fn gate_slots_free(&self, par: usize) -> Option<usize> {
        self.t.gate_slots_free(par)
    }
    fn gate_cancel(&self, a: &str, b: &str) -> (i32, String) {
        self.t.gate_cancel(a, b)
    }
    fn confine(&self, a: &str, b: &str, c: &Path, d: &str, e: &str) -> (i32, String) {
        self.t.confine(a, b, c, d, e)
    }
    fn skew_refresh(&self, r: &Path, flags: &[&str]) -> String {
        self.t.skew_refresh(r, flags)
    }
    fn ensure(&self, s: &Path) -> Vec<String> {
        self.t.ensure(s)
    }
    fn rebase_stale(&self, id: &str, repo: &str) -> i32 {
        self.t.rebase_stale(id, repo)
    }
    fn forge_pr_state(&self, r: &Path, s: &str) -> Option<String> {
        self.t.forge_pr_state(r, s)
    }
    fn forge_pr_create(
        &self,
        r: &Path,
        h: &str,
        b: &str,
        t: &str,
        body: &str,
    ) -> Result<u64, String> {
        self.t.forge_pr_create(r, h, b, t, body)
    }
    fn forge_pr_list_open(&self, r: &Path) -> Vec<(u64, String)> {
        self.t.forge_pr_list_open(r)
    }
    fn forge_pr_mergeability(&self, r: &Path, s: &str) -> Option<String> {
        self.t.forge_pr_mergeability(r, s)
    }
    fn forge_pr_red(&self, r: &Path, s: &str) -> Option<crate::ports::PrRed> {
        self.t.forge_pr_red(r, s)
    }
    fn forge_pr_automerge(&self, r: &Path, s: &str) -> Result<(), String> {
        self.t.forge_pr_automerge(r, s)
    }
}

#[test_id(tzoijc7)]
#[test]
fn a_p0_submitted_mid_pass_takes_the_next_free_slot() {
    let h = h_par(2);
    for id in ["sp-a", "sp-b", "sp-c", "sp-d"] {
        h.closed(id, id);
    }
    // In progress when the pass scanned; submitted while the first gates ran.
    let mut late = h.bead("sp-late", "in_progress", &[]);
    late.priority = 1;
    h.beads.rows.borrow_mut().insert("sp-late".into(), late);
    h.git.add("spira/sp-late", "tl");
    let inj = Injecting {
        t: &h.tools,
        h: &h,
        at_done: 1,
        n: Cell::new(0),
        inject: &|h: &H| {
            let mut hot = h.bead("sp-hot", "closed", &[]);
            hot.priority = 0;
            hot.closed_at = "2026-09-29".into();
            h.beads.rows.borrow_mut().insert("sp-hot".into(), hot);
            h.git.add("spira/sp-hot", "th");
            h.beads.rows.borrow_mut().get_mut("sp-late").unwrap().state = "SUBMITTED".into();
        },
    };
    h.pass_with(&inj).run();
    assert_eq!(
        starts(&h),
        vec!["sp-a", "sp-b", "sp-hot", "sp-late", "sp-c", "sp-d"]
    );
    assert!(
        h.logged("CHECK6 spira: candidates refreshed — 2 newly ready: spira/sp-hot spira/sp-late")
    );
    assert!(h.logged("landing: pass complete — 6 branch(es) seen, 6 movement(s)"));
}

#[test_id(tptiyyq)]
#[test]
fn a_full_admission_pool_holds_the_second_gate_back() {
    let h = h_par(3);
    for id in ["sp-a", "sp-b", "sp-c"] {
        h.closed(id, id);
    }
    h.tools.slots_free.set(Some(0));
    h.run();
    assert_eq!(
        h.tools.max_running.get(),
        1,
        "the first gate always starts; no second into a full pool"
    );
    assert_eq!(starts(&h), vec!["sp-a", "sp-b", "sp-c"]);
    assert_eq!(
        h.tools.probes.get(),
        2,
        "asked only while a gate of this pass is already in flight"
    );
}

#[test_id(t5tc0is)]
#[test]
fn a_budget_cut_waits_for_the_gates_in_flight_then_defers_the_rest() {
    let mut h = h_par(2);
    h.s.land_maxsec = 3600;
    h.s.gate_reserve = 2700;
    h.tools.gate_cost.set(1000);
    for (i, id) in ["sp-a", "sp-b", "sp-c", "sp-d"].iter().enumerate() {
        let mut b = h.bead(id, "closed", &[]);
        b.priority = i as i64;
        h.beads.rows.borrow_mut().insert(id.to_string(), b);
        h.git.add(&format!("spira/{id}"), &format!("t{i}"));
    }
    let files = Files::new(&h.s.run);
    for _ in 0..4 {
        files.bump_deferred("spira/sp-d", "spira", 1);
    }
    files.bump_deferred("spira/sp-a", "spira", 1);
    h.run();
    // a and b start together; a's completion leaves 2600s < 2700 — c is the cut; b is still
    // decided.
    assert_eq!(starts(&h), vec!["sp-a", "sp-b"]);
    assert!(
        h.logged("landing: budget cut at spira/sp-c — 2600s left, 2 branch(es) deferred in spira")
    );
    assert_eq!(files.cursor_repo().as_deref(), Some("spira"));
    assert!(h.lib.has("ask_budget_deferred spira/sp-d spira 5"));
    assert!(!h.lib.has("ask_budget_deferred spira/sp-c"));
    assert!(!files.deferred_dir().join("spira_sp-a").exists());
}

#[test_id(t9sqeei)]
#[test]
fn par_one_is_the_serial_walk_unchanged() {
    // The same scenario at PAR=1 through the concurrent-capable binary: serial gates only,
    // no probe, no refresh, and the same lines and calls as a walk that knows nothing of D14.
    let run = |par: usize| {
        let h = h_par(par);
        h.closed("sp-a", "ta");
        h.closed("sp-b", "tb");
        h.bead("sp-open", "in_progress", &[]);
        h.git.add("spira/sp-open", "to");
        h.tools.gates.borrow_mut().insert(
            "spira/sp-b".into(),
            (
                1,
                "gate: VERDICT=FAIL reason=r branch=b repo=spira suite=s\n".into(),
            ),
        );
        h.run();
        let lines: Vec<String> = h
            .out
            .lines()
            .iter()
            .map(|l| l.split_once(' ').map(|x| x.1).unwrap_or("").to_string())
            .collect();
        let calls: Vec<String> = h.lib.calls.borrow().clone();
        (
            lines,
            calls,
            h.tools.trace(),
            h.tools.probes.get(),
            h.mailbox(),
        )
    };
    let (lines, calls, trace, probes, mail) = run(1);
    assert_eq!(trace, vec!["serial spira/sp-a", "serial spira/sp-b"]);
    assert_eq!(probes, 0);
    assert!(!lines.iter().any(|l| l.contains("candidates refreshed")));
    // PAR=2 reaches the same mailbox for this input
    let (_, calls2, _, _, mail2) = run(2);
    assert_eq!(calls2, calls);
    assert_eq!(mail2, mail);
}

#[test_id(tt36kc1)]
#[test]
fn the_admission_probe_counts_free_slots_and_releases_them() {
    use std::os::unix::io::AsRawFd;
    let d = tmpdir("adm");
    assert_eq!(crate::real::admission_free(&d.join("absent"), 4), 4);
    let held = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(d.join("slot.2.lock"))
        .unwrap();
    assert_eq!(
        unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    assert_eq!(crate::real::admission_free(&d, 3), 2);
    // Released with LOCK_UN, not by drop: a child forked by another test thread while `held`
    // is open keeps a copy of its description until it execs, and a close releases the lock
    // only once every copy is gone — this assertion flipped on exactly that (1 in 5 runs).
    assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_UN) }, 0);
    drop(held);
    assert_eq!(
        crate::real::admission_free(&d, 3),
        3,
        "the probe itself holds nothing afterwards"
    );
    // Run again: a probe that released by close would leave a lock behind in any child forked
    // during it, and this second count would read one short.
    assert_eq!(crate::real::admission_free(&d, 3), 3);
}

#[test_id(tbcbe3r)]
#[test]
fn push_mode_stays_serial_at_any_par() {
    let mut h = H::new(LandMode::Hold);
    h.s.certify_par = 4;
    h.closed("sp-a", "t1");
    h.closed("sp-b", "t2");
    h.run();
    assert!(
        h.tools.trace().iter().all(|t| t.starts_with("serial")),
        "{:?}",
        h.tools.trace()
    );
}

// ──────────────────────────────────────────────────────────────────────────────
// The lifecycle switch (§9)
// ──────────────────────────────────────────────────────────────────────────────

fn pr_run(h: &H, tools: &FakePr) -> Vec<String> {
    let files = Files::new(&h.s.run);
    let p = PrPass {
        s: &h.s,
        lc: &h.lc,
        repos: &h.repos,
        beads: &h.beads,
        git: &h.git,
        lib: &h.lib,
        land_tools: &h.tools,
        procs: &h.procs,
        tools,
        files: &files,
        out: &h.out,
        refs: &h.refs,
        loud: Default::default(),
    };
    p.run();
    p.loud.into_inner()
}

fn push_fixture() -> H {
    let h = H::new(LandMode::Push);
    h.git.tree.set(true);
    h.closed("sp-a", "t1");
    h.closed("sp-b", "t2");
    h.git
        .merge_conflict
        .borrow_mut()
        .insert("spira/sp-b".into());
    h
}

#[test_id(tol0799)]
#[test]
fn push_mode_records_deliveries_through_the_machine() {
    let h = push_fixture();
    h.run();
    assert!(h.lib.has("deliver_delivered sp-a head1"));
    assert!(h.lib.has("reopen sp-b rebase-conflict"));
    assert_eq!(h.lc.probes.get(), 1, "probed once per pass");
}

/// The sim scenario `repo-modes` (sp-gqrlv6), ported: a push repository whose trunk is `master`
/// lands its branch on `master` and never pushes a `main` (`main` is never assumed:
/// `spira_config::repos::ref_branch`). The hold half is `hold_gates_notes_and_does_not_advance_the_base`.
#[test_id(typ4vp3)]
#[test]
fn a_push_repo_with_a_master_trunk_lands_on_its_master_and_never_on_a_main() {
    let mut h = push_fixture();
    let r = &mut h.repos[0];
    (r.landref, r.base_fq, r.base_branch, r.forge_ref) = (
        Some("origin/master".into()),
        Some("refs/remotes/origin/master".into()),
        "master".into(),
        Some("refs/remotes/origin/master".into()),
    );
    h.run();
    assert_eq!(
        h.lib.count("push origin landing:master"),
        1,
        "{:?}",
        h.lib.calls.borrow()
    );
    assert!(
        !h.lib
            .calls
            .borrow()
            .iter()
            .any(|c| c.contains("landing:main")),
        "no main is pushed: {:?}",
        h.lib.calls.borrow()
    );
    assert!(
        h.lib.has("deliver_delivered sp-a head1"),
        "the landing is delivered through the machine"
    );
}

#[test_id(t9c29qo)]
#[test]
fn with_the_machine_unreachable_a_push_landing_is_refused_loudly() {
    let h = push_fixture();
    *h.lc.down.borrow_mut() = Some("Access denied".into());
    h.run();
    assert!(h.logged(
        "landing: spira-lc is unreachable (Access denied) — not landing spira/sp-a this pass"
    ));
}

#[test_id(tnfblpb)]
#[test]
fn a_lifecycle_submitted_bead_without_the_label_is_certified_and_recorded() {
    let h = H::new(LandMode::QueueLocal);
    h.bead("sp-a", "SUBMITTED", &[]);
    h.git.add("spira/sp-a", "t1");
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
}

fn image_world(mode: LandMode, check: ImageCheck, paths: &[&str]) -> H {
    let h = H::new(mode);
    h.bead("sp-a", "SUBMITTED", &[]);
    h.git.add("spira/sp-a", "t1");
    h.git
        .changed
        .borrow_mut()
        .insert("t1".into(), paths.iter().map(|p| p.to_string()).collect());
    *h.tools.image.borrow_mut() = check;
    h
}

#[test_id(tfefly5)]
#[test]
fn a_local_tip_changing_a_tag_input_whose_image_is_absent_is_left_submitted_and_backed_off() {
    let h = image_world(
        LandMode::QueueLocal,
        ImageCheck::Absent("tagz".into()),
        &["flake.lock"],
    );
    h.git
        .merged_trees
        .borrow_mut()
        .insert("t1".into(), "mt1".into());
    h.run();
    assert_eq!(*h.tools.image_checks.borrow(), vec!["mt1".to_string()]);
    assert!(
        h.lc.certified.borrow().is_empty(),
        "{:?}",
        h.lc.certified.borrow()
    );
    assert!(h.logged("CHECK6 sp-a: spira/sp-a at t1 needs testenv image tagz, absent from this host — left SUBMITTED"));
    let gated = h.tools.gate_calls.borrow().len();
    h.run();
    assert_eq!(
        h.tools.gate_calls.borrow().len(),
        gated,
        "inside the backoff the tip is not gated again"
    );
}

#[test_id(tc7yt73)]
#[test]
fn an_image_the_round_executor_lacks_leaves_the_tip_submitted_naming_the_executor_and_asks_for_its_repository(
) {
    let h = image_world(
        LandMode::QueueLocal,
        ImageCheck::ExecutorAbsent {
            tag: "tagz".into(),
            executor: "adapter-x".into(),
        },
        &["flake.lock"],
    );
    h.run();
    assert!(h.lc.certified.borrow().is_empty());
    assert!(
        h.logged("needs testenv image tagz, absent from round executor adapter-x — left SUBMITTED")
    );
    assert_eq!(*h.tools.image_repos.borrow(), vec!["spira".to_string()]);
}

#[test_id(t01ivfi)]
#[test]
fn a_local_tip_whose_image_is_present_or_unreadable_is_certified_or_withheld_accordingly() {
    let h = image_world(LandMode::QueueLocal, ImageCheck::Present, &["flake.lock"]);
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);

    let h = image_world(
        LandMode::QueueLocal,
        ImageCheck::Unreadable("no round-vm".into()),
        &["flake.lock"],
    );
    h.run();
    assert!(h.lc.certified.borrow().is_empty());
    assert!(h.logged("cannot check its testenv image (no round-vm)"));
}

#[test_id(t5alj2b)]
#[test]
fn a_tip_touching_no_tag_input_or_in_forge_mode_never_asks_for_the_image() {
    let h = image_world(
        LandMode::QueueLocal,
        ImageCheck::Absent("tagz".into()),
        &["README.md"],
    );
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
    assert!(h.tools.image_checks.borrow().is_empty());

    let h = image_world(
        LandMode::Queue,
        ImageCheck::Absent("tagz".into()),
        &["flake.lock"],
    );
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
    assert!(h.tools.image_checks.borrow().is_empty());
}

#[test_id(tin5bui)]
#[test]
fn a_base_fix_on_a_local_tag_input_mover_with_the_image_absent_is_not_certified() {
    let h = H::new(LandMode::QueueLocal);
    let mut fix = h.bead("sp-fix", "closed", &[]);
    fix.external_ref = Some("basefail:spira:test-x.sh".into());
    h.beads.rows.borrow_mut().insert("sp-fix".into(), fix);
    h.git.add("spira/sp-fix", "tf");
    h.git
        .changed
        .borrow_mut()
        .insert("tf".into(), vec!["flake.lock".into()]);
    *h.tools.image.borrow_mut() = ImageCheck::Absent("tagz".into());
    let out = "--- base\ntest-x.sh RED\n--- this branch\ntest-x.sh ok\ngate: VERDICT=BASE_FAIL reason=base-red branch=b repo=spira suite=test-x.sh\n";
    h.tools
        .gates
        .borrow_mut()
        .insert("spira/sp-fix".into(), (76, out.into()));
    h.run();
    assert!(
        h.lc.certified.borrow().is_empty(),
        "{:?}",
        h.lc.certified.borrow()
    );
    assert!(h.logged("needs testenv image tagz"));
}

#[test_id(tmjvzgx)]
#[test]
fn a_refused_gatepass_leaves_the_bead_uncertified() {
    let h = H::new(LandMode::QueueLocal);
    h.bead("sp-a", "SUBMITTED", &[]);
    h.git.add("spira/sp-a", "t1");
    h.lc.refuse_pass.set(true);
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
}

#[test_id(t1g8y9o)]
#[test]
fn a_gatepass_refused_for_a_held_tip_resubmits_the_branch_tip_and_certifies() {
    let h = H::new(LandMode::QueueLocal);
    h.bead("sp-a", "SUBMITTED", &[]);
    h.git.add("spira/sp-a", "t2");
    *h.lc.held_tip.borrow_mut() = Some("t1".into());
    h.run();
    assert_eq!(*h.lc.resubmits.borrow(), vec!["sp-a t2"]);
    assert_eq!(
        *h.lc.certified.borrow(),
        vec!["sp-a t2 pass", "sp-a t2 pass"]
    );
    assert!(!h.logged("not offered again"));
    h.run();
    assert_eq!(h.lc.resubmits.borrow().len(), 1);
}

#[test_id(twrl6d9)]
#[test]
fn a_beadless_branch_already_on_the_base_is_not_reported_as_not_landed() {
    let h = H::new(LandMode::Queue);
    h.git.add("spira/hand-landed", "t1");
    h.git.merged.borrow_mut().insert("spira/hand-landed".into());
    h.run();
    assert!(!h.logged("CHECK6 hand-landed: spira/hand-landed not landed"));
    assert!(h.lc.certified.borrow().is_empty());
}

#[test_id(t7rgbkx)]
#[test]
fn an_unsettled_bead_whose_branch_is_already_on_the_base_is_not_reported_as_not_landed() {
    let h = H::new(LandMode::Queue);
    h.bead("sp-open", "in_progress", &[]);
    h.git.add("spira/sp-open", "t1");
    h.git.merged.borrow_mut().insert("spira/sp-open".into());
    h.run();
    assert!(!h.logged("CHECK6 sp-open: spira/sp-open not landed"));
    assert!(h.lc.certified.borrow().is_empty());
}

#[test_id(tl5s4e7)]
#[test]
fn a_beadless_branch_off_the_base_is_still_reported_as_not_landed() {
    let h = H::new(LandMode::Queue);
    h.git.add("spira/hand-built", "t1");
    h.run();
    assert!(h.logged(
        "CHECK6 hand-built: spira/hand-built not landed — its bead is - and no dwarf holds it"
    ));
}

#[test_id(tvrii3u)]
#[test]
fn a_refused_gatepass_is_not_offered_again_for_the_same_tip() {
    let h = H::new(LandMode::QueueLocal);
    h.bead("sp-a", "SUBMITTED", &[]);
    h.git.add("spira/sp-a", "t1");
    h.lc.refuse_pass.set(true);
    h.run();
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
    h.git.refs.borrow_mut().clear();
    h.git.add("spira/sp-a", "t2");
    h.run();
    assert_eq!(
        *h.lc.certified.borrow(),
        vec!["sp-a t1 pass", "sp-a t2 pass"]
    );
}

/// sp-vn19s, local acceptance on d40bbb589 (phase A, push-mode scratch repo): the model
/// finishes with `work submit`, never a bd close, and the push gate's own GatePass moves the
/// row SUBMITTED -> CERTIFIED before the land. CERTIFIED is past the builder (handed on), so
/// the pass lands it rather than refusing it as "now open (was closed at scan time)".
#[test_id(twnpaow)]
#[test]
fn on_push_mode_lands_a_lifecycle_certified_bead_without_a_close() {
    let h = H::new(LandMode::Push);
    h.git.tree.set(true);
    h.bead("sp-a", "CERTIFIED", &[]);
    h.git.add("spira/sp-a", "t1");
    h.run();
    assert!(!h.logged(
        "CHECK6 sp-a: spira/sp-a not landed — its bead is CERTIFIED and no dwarf holds it"
    ));
    assert!(
        h.lib.has("deliver_delivered sp-a head1"),
        "{:?}",
        h.lib.calls.borrow()
    );
}

/// sp-vn19s: a queued repository's CERTIFIED beads belong to the batcher: the pass must not
/// certify them again (that would re-gate a certified tip every pass).
#[test_id(t3pg8fv)]
#[test]
fn on_queue_mode_a_certified_bead_is_not_walked_again() {
    let h = H::new(LandMode::QueueLocal);
    h.bead("sp-a", "CERTIFIED", &[]);
    h.git.add("spira/sp-a", "t1");
    h.run();
    assert!(h.lc.certified.borrow().is_empty());
}

/// A SUBMITTED row whose branch moved on is offered for certification at the branch's live
/// tip only: the machine's own tip check (TipMismatch) is the judge, never a tip remembered
/// here.
#[test_id(tlskgrx)]
#[test]
fn a_submitted_bead_is_certified_only_at_its_live_tip() {
    let h = H::new(LandMode::QueueLocal);
    h.bead("sp-a", "SUBMITTED", &[]);
    h.git.add("spira/sp-a", "t2");
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t2 pass"]);
}

fn held_submitted(h: &H, holds: &[&str]) {
    h.bead("sp-a", "SUBMITTED", &[]);
    let mut row = h.beads.rows.borrow().get("sp-a").unwrap().clone();
    row.holds = holds.iter().map(|s| s.to_string()).collect();
    h.beads.rows.borrow_mut().insert("sp-a".into(), row);
    h.git.add("spira/sp-a", "t1");
}

#[test_id(tvgj0to)]
#[test]
fn a_submitted_bead_held_only_manual_is_gated_inline() {
    let h = H::new(LandMode::QueueLocal);
    held_submitted(&h, &["manual"]);
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
    assert!(h.logged("gated; the hold keeps it out of the cut"));
}

#[test_id(tu012hc)]
#[test]
fn a_submitted_bead_held_only_manual_is_queued_for_gate_worker() {
    let h = h_worker(LandMode::QueueLocal);
    held_submitted(&h, &["manual"]);
    h.run();
    assert_eq!(crate::gateq::GateQueue::new(&h.s.run).queued().len(), 1);
    file_verdict(&h, "sp-a", "t1", 0, "");
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
}

#[test_id(t065vio)]
#[test]
fn a_submitted_bead_held_by_the_legacy_operator_alias_is_gated_like_manual() {
    let h = H::new(LandMode::QueueLocal);
    held_submitted(&h, &["operator"]);
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
}

#[test_id(t00j3sd)]
#[test]
fn a_submitted_bead_held_manual_and_wait_is_not_gated() {
    let h = H::new(LandMode::QueueLocal);
    held_submitted(&h, &["manual", "wait"]);
    h.run();
    assert!(h.lc.certified.borrow().is_empty());
    assert!(h.logged("not gated until the hold lifts"));
    assert!(!h.logged("gated; the hold keeps it out of the cut"));
}

fn waiting_until(h: &H, holds: &[&str], reason: &str) {
    held_submitted(h, holds);
    let mut row = h.beads.rows.borrow().get("sp-a").unwrap().clone();
    row.reason = Some(reason.into());
    h.beads.rows.borrow_mut().insert("sp-a".into(), row);
}

#[test_id(tq0gl7w)]
#[test]
fn an_expired_wait_is_lifted_and_the_bead_gated_in_the_same_pass() {
    let h = H::new(LandMode::QueueLocal);
    waiting_until(&h, &["wait"], "snooze-until:900");
    h.run();
    assert_eq!(*h.lc.unholds.borrow(), vec!["sp-a wait"]);
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
    assert!(!h.logged("not gated until the hold lifts"));
}

#[test_id(t5xb2mk)]
#[test]
fn an_expired_wait_beside_another_blocking_hold_is_lifted_and_the_bead_stays_held() {
    let h = H::new(LandMode::QueueLocal);
    waiting_until(&h, &["wait", "ask"], "snooze-until:900");
    h.run();
    assert_eq!(*h.lc.unholds.borrow(), vec!["sp-a wait"]);
    assert!(h.lc.certified.borrow().is_empty());
    assert!(h.logged("not gated until the hold lifts"));
}

#[test_id(tr9d4vc)]
#[test]
fn an_unexpired_or_untimed_wait_is_neither_lifted_nor_gated() {
    for reason in ["snooze-until:2000", "sp-blocker"] {
        let h = H::new(LandMode::QueueLocal);
        waiting_until(&h, &["wait"], reason);
        h.run();
        assert!(h.lc.unholds.borrow().is_empty(), "{reason}");
        assert!(h.lc.certified.borrow().is_empty(), "{reason}");
        assert!(h.logged("not gated until the hold lifts"), "{reason}");
    }
}

#[test_id(tm3h8ze)]
#[test]
fn a_refused_lift_of_an_expired_wait_is_logged_and_the_bead_stays_held() {
    let h = H::new(LandMode::QueueLocal);
    h.lc.refuse_unhold.set(true);
    waiting_until(&h, &["wait"], "snooze-until:900");
    h.run();
    assert!(h.lc.certified.borrow().is_empty());
    assert!(h.logged("could not lift its expired wait hold"));
}

/// sp-mve9i: a bead still with its builder (READY, WORKING, REWORK) is never certified,
/// whatever bd or a label says.
#[test_id(tr5pk71)]
#[test]
fn a_bead_the_builder_still_holds_is_never_certified() {
    for st in ["READY", "WORKING", "REWORK"] {
        let h = H::new(LandMode::QueueLocal);
        h.bead("sp-a", st, &["spira-submitted"]);
        h.git.add("spira/sp-a", "t1");
        h.run();
        assert!(h.lc.certified.borrow().is_empty(), "{st}");
    }
}

#[test_id(t3lso5k)]
#[test]
fn the_pr_pass_proves_content_deliveries_and_is_loud_when_the_machine_fails() {
    let h = H::new(LandMode::Pr);
    h.closed("sp-merged", "t3");
    h.git.content.borrow_mut().insert("spira/sp-merged".into());
    h.git
        .shas
        .borrow_mut()
        .insert("refs/remotes/origin/main".into(), "M".into());
    let tools = FakePr::default();
    assert!(pr_run(&h, &tools).is_empty());
    assert_eq!(*tools.delivered.borrow(), vec!["sp-merged M"]);

    let h = H::new(LandMode::Pr);
    h.closed("sp-merged", "t3");
    h.git.content.borrow_mut().insert("spira/sp-merged".into());
    h.git
        .shas
        .borrow_mut()
        .insert("refs/remotes/origin/main".into(), "M".into());
    let tools = FakePr::default();
    *tools.fail.borrow_mut() = Some("show exited 1: Access denied".into());
    let loud = pr_run(&h, &tools);
    assert_eq!(
        loud,
        vec!["landing-pass: sp-merged: LIFECYCLE: the Delivered event did not happen (show exited 1: Access denied) — the next pass tries again"]
    );
    assert!(
        pr_run(&h, &tools).len() == 1,
        "a refused delivery is tried again next pass"
    );
}

#[test_id(tduvaqp)]
#[test]
fn the_pr_pass_reads_the_settled_marker_before_asking_git() {
    let h = H::new(LandMode::Pr);
    h.closed("sp-merged", "t3");
    Files::new(&h.s.run).settle_content("spira/sp-merged", "t3");
    pr_run(&h, &FakePr::default());
    assert!(
        !h.git.called("content_on_base", "spira/sp-merged"),
        "{:?}",
        h.git.calls.borrow()
    );
}

#[test_id(trjx8nj)]
#[test]
fn the_pr_pass_proves_a_content_delivery_once_per_tip() {
    let h = H::new(LandMode::Pr);
    h.closed("sp-merged", "t3");
    h.git.content.borrow_mut().insert("spira/sp-merged".into());
    h.git
        .shas
        .borrow_mut()
        .insert("refs/remotes/origin/main".into(), "M".into());
    let tools = FakePr::default();
    pr_run(&h, &tools);
    pr_run(&h, &tools);
    assert_eq!(*tools.delivered.borrow(), vec!["sp-merged M"]);
}

#[test_id(tdwludf)]
#[test]
fn halt_children_run_under_conf_path_then_spira_path_then_inherit() {
    use crate::halt::child_path;
    // conf.sh's answer wins: it already put SPIRA_PATH (from env or the typed config) first.
    assert_eq!(
        child_path(Some("conf:bin"), Some("sp"), Some("usr/bin")).as_deref(),
        Some("conf:bin")
    );
    // No context (unloadable conf): SPIRA_PATH is prepended, as conf.sh would have.
    assert_eq!(
        child_path(None, Some("sp"), Some("usr/bin")).as_deref(),
        Some("sp:usr/bin")
    );
    assert_eq!(
        child_path(Some(""), Some("sp"), None).as_deref(),
        Some("sp")
    );
    // Neither: inherit (None leaves the Command's PATH alone).
    assert_eq!(child_path(None, None, Some("usr/bin")), None);
    assert_eq!(child_path(None, Some(""), Some("usr/bin")), None);
}

// ──────────────────────────────────────────────────────────────────────────────
// gate-worker: the pass queues the gate and applies the verdict it filed
// ──────────────────────────────────────────────────────────────────────────────

fn h_worker(mode: LandMode) -> H {
    let mut h = H::new(mode);
    h.s.gate_worker = true;
    h
}

fn file_verdict(h: &H, id: &str, tip: &str, rc: i32, out: &str) {
    let q = crate::gateq::GateQueue::new(&h.s.run);
    let job = crate::gateq::Job::new("spira", &format!("spira/{id}"), id, tip, false);
    q.enqueue(&job).unwrap();
    q.claim(0).unwrap();
    q.complete(
        0,
        &crate::gateq::Done {
            job,
            run: GateRun::parse(rc, out.into()),
            started_ms: 1,
            finished_ms: 2,
            gate: String::new(),
        },
    )
    .unwrap();
}

#[test_id(ti668qc)]
#[test]
fn a_pass_with_a_gate_worker_queues_every_branch_and_no_budget_can_cut_it() {
    let mut h = h_worker(LandMode::QueueLocal);
    h.s.land_maxsec = 3600;
    h.s.gate_reserve = 99_999;
    for (i, id) in ["sp-a", "sp-b", "sp-c", "sp-d"].iter().enumerate() {
        h.closed(id, &format!("t{i}"));
    }
    h.run();
    assert!(
        h.tools.gate_calls.borrow().is_empty(),
        "the pass must not run a gate itself"
    );
    assert!(!h.logged("budget cut"), "{:?}", h.out.lines());
    let q = crate::gateq::GateQueue::new(&h.s.run);
    assert_eq!(q.queued().len(), 4);
    assert!(!h.lib.has("CERTIFIED"));
}

#[test_id(tpaa8iz)]
#[test]
fn a_pass_publishes_queued_on_the_beads_gate_topic_as_it_enqueues_and_not_again() {
    let h = h_worker(LandMode::QueueLocal);
    h.closed("sp-a", "t1");
    h.run();
    h.run();
    let said = h.said.lock().unwrap().clone();
    assert_eq!(
        said,
        [(
            "gate/spira/sp-a".to_string(),
            serde_json::json!({"phase": "queued", "branch": "spira/sp-a", "tip": "t1"})
        )]
    );
}

#[test_id(t4ugows)]
#[test]
fn a_submitted_bead_is_gated_while_its_builder_is_still_alive() {
    for mode in [LandMode::Queue, LandMode::QueueLocal] {
        let h = h_worker(mode);
        h.closed("sp-a", "t1");
        h.procs.live.borrow_mut().insert("sp-a".into());
        h.run();
        assert_eq!(
            crate::gateq::GateQueue::new(&h.s.run).queued().len(),
            1,
            "{:?}",
            h.out.lines()
        );
        assert!(h.logged("CHECK6 sp-a: spira/sp-a queued for gate-worker at t1"));
        assert!(!h.logged("deferring the land"));
    }
    let mut h = H::new(LandMode::Queue);
    h.s.gate_worker = false;
    h.closed("sp-a", "t1");
    h.procs.live.borrow_mut().insert("sp-a".into());
    h.run();
    let calls = h.tools.gate_calls.borrow();
    assert_eq!(calls.len(), 1, "{:?}", h.out.lines());
    assert_eq!(calls[0].0, "spira/sp-a");
    assert!(!h.logged("deferring the land"));
}

#[test_id(t891w8z)]
#[test]
fn a_branch_already_queued_is_not_queued_twice() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.run();
    h.run();
    assert_eq!(crate::gateq::GateQueue::new(&h.s.run).queued().len(), 1);
    assert!(h.logged("CHECK6 sp-a: spira/sp-a is already with gate-worker at t1"));
}

#[test_id(tiiygyk)]
#[test]
fn an_over_cap_verdict_from_gate_worker_is_gated_again_after_the_backoff() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    let over_cap = "gate: VERDICT=FAIL reason=over-cap branch=b repo=spira suite=- (killed)\n";
    let q = crate::gateq::GateQueue::new(&h.s.run);
    file_verdict(&h, "sp-a", "t1", 1, over_cap);
    h.run();
    assert!(
        q.queued().is_empty(),
        "inside the backoff the tip is not queued again"
    );
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    assert_eq!(
        q.queued().len(),
        1,
        "one over-cap is not yet proof the host cannot gate this tip"
    );
    assert!(!h.logged("not gated again"));
}

#[test_id(t8b2cwj)]
#[test]
fn an_unjudged_tip_is_gated_again_after_the_backoff_and_never_deferred() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    file_verdict(
        &h,
        "sp-a",
        "t1",
        75,
        "gate: VERDICT=NO_VERDICT reason=deadline branch=b repo=spira suite=- (late)\n",
    );
    h.run();
    assert!(
        q.queued().is_empty(),
        "inside the backoff the tip is not queued again"
    );
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    assert_eq!(q.queued().len(), 1, "{:?}", h.lib.calls.borrow());
    assert_eq!(q.queued()[0].tip, "t1");
}

#[test_id(tbb76t3)]
#[test]
fn a_tip_killed_over_cap_twice_is_gated_again_after_the_backoff_not_deferred() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    let over_cap = "gate: VERDICT=FAIL reason=over-cap branch=b repo=spira suite=- (killed)\n";
    let q = crate::gateq::GateQueue::new(&h.s.run);
    file_verdict(&h, "sp-a", "t1", 1, over_cap);
    h.run();
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    q.claim(0).unwrap();
    q.discard(
        0,
        &crate::gateq::Job::new("spira", "spira/sp-a", "sp-a", "t1", false),
    );
    file_verdict(&h, "sp-a", "t1", 1, over_cap);
    h.run();
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    assert_eq!(q.queued().len(), 1, "{:?}", h.lib.calls.borrow());
    assert!(!h.lib.has("event gate.exhausted"));
}

#[test_id(tpj64g0)]
#[test]
fn an_unjudged_tip_is_not_held_and_not_gated_again_when_its_incident_cannot_be_filed() {
    let mut h = h_worker(LandMode::Queue);
    h.s.noverdict_max = 1;
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    *h.lib.incident_out.borrow_mut() = Some(Err(1));
    file_verdict(
        &h,
        "sp-a",
        "t1",
        75,
        "gate: VERDICT=NO_VERDICT reason=deadline branch=b repo=spira suite=- (x)\n",
    );
    h.run();
    assert!(h.lc.holds.borrow().is_empty(), "{:?}", h.lc.holds.borrow());
    assert!(h.logged("the gate-unjudged incident was not filed"));
    assert!(h.logged("incident not filed"));
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    assert!(q.queued().is_empty());
}

#[test_id(tay35nr)]
#[test]
fn past_the_bound_an_unjudged_tip_is_not_held_and_not_gated_again_and_one_incident_is_filed() {
    let mut h = h_worker(LandMode::Queue);
    h.s.noverdict_max = 2;
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    let unjudged =
        "gate: VERDICT=NO_VERDICT reason=deadline branch=b repo=spira suite=- (late gate output)\n";
    for i in 0..2 {
        if i > 0 {
            h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
        }
        file_verdict(&h, "sp-a", "t1", 75, unjudged);
        h.run();
    }
    assert!(h.lc.holds.borrow().is_empty(), "{:?}", h.lc.holds.borrow());
    assert_eq!(
        h.lib
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("incident "))
            .count(),
        1
    );
    assert!(h
        .lib
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("incident ") && c.contains("late gate output")));
    assert!(h
        .lib
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("incident gate-unjudged spira gate-unjudged:spira:deadline ")));
    assert!(h.logged("not gated again until") && h.logged("it stays in the round pool"));
    assert!(!h.lib.has("reopen"));
    assert!(q.queued().is_empty());

    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    assert!(q.queued().is_empty());
    assert_eq!(
        h.lib
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("incident "))
            .count(),
        1
    );

    h.clock
        .t
        .set(h.clock.t.get() + h.s.noverdict_class_window as u64 + 1);
    h.run();
    assert_eq!(q.queued().len(), 1, "{:?}", h.out.lines());
    assert_eq!(q.queued()[0].tip, "t1");
}

fn host_verdict(h: &H, first_or_second: &str) {
    file_verdict(
        h,
        "sp-a",
        "t1",
        75,
        &format!("gate: host outcome: the judge ruled the host.\n{first_or_second}\ngate: VERDICT=NO_VERDICT reason=host branch=b repo=spira suite=-\n"),
    );
    h.run();
}

fn incidents(h: &H) -> Vec<String> {
    h.lib
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("incident "))
        .cloned()
        .collect()
}

#[test_id(thlf73r)]
#[test]
fn a_host_outcome_is_gated_again_and_the_second_in_a_row_raises_one_item_instead_of_a_third() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    host_verdict(&h, "first run's output");
    assert!(h
        .lib
        .find("note sp-a")
        .contains("the judge ruled the host."));
    assert!(incidents(&h).is_empty());
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    assert_eq!(q.queued().len(), 1, "{:?}", h.out.lines());

    host_verdict(&h, "second run's output");
    let filed = incidents(&h);
    assert_eq!(filed.len(), 1, "{filed:?}");
    assert!(
        filed[0].contains("first run's output") && filed[0].contains("second run's output"),
        "{filed:?}"
    );
    assert!(!h.lib.has("reopen") && !h.lib.has("noverdict"));
    assert!(h.lc.holds.borrow().is_empty() && h.lc.reds.borrow().is_empty());
    h.clock
        .t
        .set(h.clock.t.get() + h.s.noverdict_class_window as u64 + 1);
    h.run();
    assert!(q.queued().is_empty(), "no third run");
    // what `queue regate` does
    Files::new(&h.s.run).clear_backoff("spira/sp-a");
    h.run();
    assert_eq!(q.queued().len(), 1, "{:?}", h.out.lines());
}

#[test_id(t003pal)]
#[test]
fn host_outcomes_with_another_verdict_between_them_are_not_in_a_row() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    host_verdict(&h, "one");
    file_verdict(
        &h,
        "sp-a",
        "t1",
        75,
        "gate: VERDICT=NO_VERDICT reason=lock-timeout branch=b repo=spira suite=-\n",
    );
    h.run();
    host_verdict(&h, "two");
    assert!(incidents(&h).is_empty(), "{:?}", incidents(&h));
}

#[test_id(tk0j4tf)]
#[test]
fn a_red_the_row_refuses_as_withdrawn_reopens_nothing_and_the_tip_is_gated_again() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.lc.red_withdrawn.set(true);
    let out =
        "gate: STARTED=41\ngate: VERDICT=FAIL reason=branch-red branch=b repo=spira suite=-\n";
    assert_eq!(GateRun::parse(1, out.into()).started, 41);
    file_verdict(&h, "sp-a", "t1", 1, out);
    h.run();
    assert_eq!(h.lc.reds.borrow().len(), 1);
    assert!(!h.lib.has("reopen"), "{:?}", h.lib.calls.borrow());
    h.run();
    assert_eq!(
        crate::gateq::GateQueue::new(&h.s.run).queued().len(),
        1,
        "{:?}",
        h.out.lines()
    );
}

/// The lifecycle row's `reason`, as the store would hold it after an event.
fn set_row_reason(h: &H, id: &str, reason: Option<&str>) {
    h.beads.rows.borrow_mut().get_mut(id).unwrap().reason = reason.map(str::to_string);
}

/// A certifies-nothing verdict filed at `sp-a`'s tip, pass after pass, never re-gated inside
/// the window and gated again once the branch moves.
fn certifies_nothing_across_the_window(h: &H) {
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    let word = spira_config::gate_source::CERTIFIES_NOTHING;
    for _ in 0..=h.s.noverdict_max {
        file_verdict(
            h,
            "sp-a",
            "t1",
            75,
            &format!("gate: VERDICT=NO_VERDICT reason={word} branch=b repo=spira suite=- (x)\n"),
        );
        h.run();
        assert!(q.queued().is_empty(), "{:?}", h.out.lines());
        h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
        if h.lc
            .certified
            .borrow()
            .iter()
            .any(|c| c.ends_with(" nothing"))
        {
            set_row_reason(h, "sp-a", Some("gate-certifies-nothing"));
        }
    }
    assert!(
        !h.lib
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("incident ") || c.starts_with("noverdict")),
        "{:?}",
        h.lib.calls.borrow()
    );
    assert!(h.lc.holds.borrow().is_empty(), "{:?}", h.lc.holds.borrow());
}

const DECLARES_TIERS: &str = "[tier.unit]\ncmd = \"x\"\n";

#[test_id(tcn1st7)]
#[test]
fn a_certifies_nothing_branch_is_admitted_in_its_first_pass_and_no_gate_job_is_queued() {
    let q = |h: &H| crate::gateq::GateQueue::new(&h.s.run);
    let h = h_worker(LandMode::Queue);
    h.git
        .files
        .borrow_mut()
        .insert(".spira/testenv.toml".into(), DECLARES_TIERS.into());
    h.closed("sp-a", "t1");
    h.run();
    assert!(q(&h).queued().is_empty(), "{:?}", h.out.lines());
    assert_eq!(*h.lc.certified.borrow(), ["sp-a t1 nothing"]);
    assert!(h.logged("certifies nothing — admitted to its batch provisionally"));

    let control = h_worker(LandMode::Queue);
    control.closed("sp-a", "t1");
    control.run();
    assert_eq!(q(&control).queued().len(), 1, "{:?}", control.out.lines());
}

fn gated_again_at_a_new_tip(h: &H) {
    let q = crate::gateq::GateQueue::new(&h.s.run);
    h.run();
    assert!(q.queued().is_empty(), "{:?}", h.out.lines());
    h.git.refs.borrow_mut().retain(|(b, _)| b != "spira/sp-a");
    h.git.add("spira/sp-a", "t9");
    h.run();
    assert!(q.queued().iter().any(|j| j.tip == "t9"));
}

#[test_id(t3yqb5s)]
#[test]
fn under_queue_forge_a_certifies_nothing_verdict_is_recorded_on_the_row_and_never_as_a_pass() {
    let h = h_worker(LandMode::Queue);
    certifies_nothing_across_the_window(&h);
    assert_eq!(*h.lc.certified.borrow(), ["sp-a t1 nothing"]);
    assert!(
        h.logged("certifies nothing — admitted to its batch provisionally"),
        "{:?}",
        h.out.lines()
    );
    gated_again_at_a_new_tip(&h);
}

fn write_backoff(h: &H, text: &str) {
    let dir = h.s.run.join("gate-backoff");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(spira_config::branch_key::branch_key("spira/sp-a")),
        text,
    )
    .unwrap();
}

#[test_id(tyyjw5e)]
#[test]
fn a_back_off_from_another_release_is_gated_once_and_the_fresh_one_is_honoured() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    write_backoff(
        &h,
        &format!("t1\n{}\nrelease=/elsewhere\n", h.clock.t.get() + 86_400),
    );
    h.run();
    assert_eq!(
        q.queued()
            .iter()
            .map(|j| j.tip.as_str())
            .collect::<Vec<_>>(),
        ["t1"],
        "{:?}",
        h.out.lines()
    );
    assert!(
        h.logged("carries a back-off from another release"),
        "{:?}",
        h.out.lines()
    );
    h.run();
    let said = h
        .out
        .lines()
        .iter()
        .filter(|l| l.contains("carries a back-off from another release"))
        .count();
    assert_eq!(said, 1, "{:?}", h.out.lines());

    let word = spira_config::gate_source::CERTIFIES_NOTHING;
    file_verdict(
        &h,
        "sp-a",
        "t1",
        75,
        &format!("gate: VERDICT=NO_VERDICT reason={word} branch=b repo=spira suite=- (x)\n"),
    );
    h.run();
    set_row_reason(&h, "sp-a", Some("gate-certifies-nothing"));
    h.run();
    assert!(q.queued().is_empty(), "{:?}", h.out.lines());
}

#[test_id(tjzjq8a)]
#[test]
fn an_inline_gate_runs_past_a_back_off_from_another_release() {
    let mut h = H::new(LandMode::Queue);
    h.s.gate_worker = false;
    h.closed("sp-a", "t1");
    write_backoff(&h, &format!("t1\n{}\n", h.clock.t.get() + 86_400));
    h.tools.gates.borrow_mut().insert(
        "spira/sp-a".into(),
        (
            75,
            "gate: VERDICT=NO_VERDICT reason=deadline branch=b repo=spira suite=-\n".into(),
        ),
    );
    h.run();
    assert_eq!(h.tools.gate_calls.borrow().len(), 1, "{:?}", h.out.lines());
    assert!(
        h.logged("carries a back-off from another release"),
        "{:?}",
        h.out.lines()
    );
    h.run();
    assert_eq!(h.tools.gate_calls.borrow().len(), 1, "{:?}", h.out.lines());
}

fn back_off_record(h: &H, id: &str) -> Option<String> {
    let key = spira_config::branch_key::branch_key(&format!("spira/{id}"));
    std::fs::read_to_string(h.s.run.join("gate-backoff").join(key)).ok()
}

#[test_id(tzv1wkd)]
#[test]
fn a_pass_keeps_only_the_back_off_records_that_can_still_hold_a_gate() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-live", "t1");
    h.bead("sp-old", "closed", &[]);
    h.bead("sp-gone", "LANDED", &[]);
    let files = Files::new(&h.s.run);
    let later = h.clock.t.get() + 86_400;
    files.back_off("spira/sp-old", "t1", h.clock.t.get());
    files.back_off("spira/sp-live", "t1", later);
    files.back_off("spira/sp-gone", "t1", later);
    files.back_off("spira/sp-nobead", "t1", later);
    let live = back_off_record(&h, "sp-live");
    h.run();
    assert_eq!(back_off_record(&h, "sp-old"), None);
    assert_eq!(back_off_record(&h, "sp-gone"), None);
    assert_eq!(back_off_record(&h, "sp-nobead"), None);
    assert_eq!(back_off_record(&h, "sp-live"), live);
}

#[test_id(tu2wa6x)]
#[test]
fn a_live_back_off_on_a_rework_bead_is_kept() {
    let h = h_worker(LandMode::Queue);
    h.bead("sp-red", "REWORK", &[]);
    Files::new(&h.s.run).back_off("spira/sp-red", "t1", h.clock.t.get() + 86_400);
    let live = back_off_record(&h, "sp-red");
    h.run();
    assert_eq!(back_off_record(&h, "sp-red"), live);
}

#[test_id(t6nssci)]
#[test]
fn an_unreachable_machine_removes_expired_back_offs_and_no_live_one() {
    let h = h_worker(LandMode::Queue);
    let files = Files::new(&h.s.run);
    files.back_off("spira/sp-old", "t1", h.clock.t.get());
    files.back_off("spira/sp-live", "t1", h.clock.t.get() + 86_400);
    let live = back_off_record(&h, "sp-live");
    *h.lc.down.borrow_mut() = Some("down".into());
    h.run();
    assert_eq!(back_off_record(&h, "sp-old"), None);
    assert_eq!(back_off_record(&h, "sp-live"), live);
}

#[test_id(t8a4s61)]
#[test]
fn a_cleared_back_off_is_queued_on_the_next_pass() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    let files = Files::new(&h.s.run);
    files.back_off("spira/sp-a", "t1", h.clock.t.get() + 86_400);
    h.run();
    assert!(q.queued().is_empty(), "{:?}", h.out.lines());
    files.clear_backoff("spira/sp-a");
    h.run();
    assert_eq!(q.queued().len(), 1, "{:?}", h.out.lines());
}

#[test_id(ti3iym5)]
#[test]
fn under_queue_local_a_certifies_nothing_verdict_records_nothing() {
    let h = h_worker(LandMode::QueueLocal);
    certifies_nothing_across_the_window(&h);
    assert!(
        h.lc.certified.borrow().is_empty(),
        "{:?}",
        h.lc.certified.borrow()
    );
    assert!(h.logged("the bead stays SUBMITTED"), "{:?}", h.out.lines());
    gated_again_at_a_new_tip(&h);
}

#[test_id(t2xa3zg)]
#[test]
fn a_row_returned_to_submitted_without_the_mark_is_gated_again_inside_the_window() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    let word = spira_config::gate_source::CERTIFIES_NOTHING;
    file_verdict(
        &h,
        "sp-a",
        "t1",
        75,
        &format!("gate: VERDICT=NO_VERDICT reason={word} branch=b repo=spira suite=- (x)\n"),
    );
    h.run();
    set_row_reason(&h, "sp-a", Some("gate-certifies-nothing"));
    h.run();
    assert!(
        q.queued().is_empty(),
        "a marked row waits out the window: {:?}",
        h.out.lines()
    );
    // A batch that closed requeues its member to SUBMITTED with no reason.
    set_row_reason(&h, "sp-a", None);
    h.run();
    assert_eq!(
        q.queued()
            .iter()
            .map(|j| j.tip.as_str())
            .collect::<Vec<_>>(),
        ["t1"],
        "{:?}",
        h.out.lines()
    );
}

#[test_id(t318eae)]
#[test]
fn a_row_marked_at_a_tip_the_branch_left_is_moved_to_the_gated_tip_and_marked_there() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t9");
    set_row_reason(&h, "sp-a", Some("gate-certifies-nothing"));
    *h.lc.held_tip.borrow_mut() = Some("t1".into());
    let word = spira_config::gate_source::CERTIFIES_NOTHING;
    file_verdict(
        &h,
        "sp-a",
        "t9",
        75,
        &format!("gate: VERDICT=NO_VERDICT reason={word} branch=b repo=spira suite=- (x)\n"),
    );
    h.run();
    assert_eq!(*h.lc.resubmits.borrow(), ["sp-a t9"], "{:?}", h.out.lines());
    assert_eq!(
        *h.lc.certified.borrow(),
        ["sp-a t9 nothing", "sp-a t9 nothing"],
        "refused at the old tip, taken at the new"
    );
}

#[test_id(tcjuwnn)]
#[test]
fn a_mark_the_lifecycle_did_not_take_is_tried_again_after_the_short_backoff() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.lc.refuse_nothing.set(true);
    let q = crate::gateq::GateQueue::new(&h.s.run);
    let word = spira_config::gate_source::CERTIFIES_NOTHING;
    file_verdict(
        &h,
        "sp-a",
        "t1",
        75,
        &format!("gate: VERDICT=NO_VERDICT reason={word} branch=b repo=spira suite=- (x)\n"),
    );
    h.run();
    assert!(!h.logged("admitted to its batch"), "{:?}", h.out.lines());
    assert!(q.queued().is_empty());
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    assert_eq!(q.queued().len(), 1, "{:?}", h.out.lines());
}

#[test_id(t1ld90o)]
#[test]
fn under_queue_forge_a_failing_gate_still_records_red() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    file_verdict(
        &h,
        "sp-a",
        "t1",
        1,
        "gate: VERDICT=FAIL reason=branch-red branch=b repo=spira suite=- (x)\n",
    );
    h.run();
    assert_eq!(*h.lc.certified.borrow(), ["sp-a t1 red"]);
}

#[test_id(tqfvhys)]
#[test]
fn a_new_tip_lifts_the_unjudged_stop_inside_the_window() {
    let h = h_with_unjudged_incident();
    let q = crate::gateq::GateQueue::new(&h.s.run);
    assert!(q.queued().is_empty());
    h.git.refs.borrow_mut().retain(|(b, _)| b != "spira/sp-a");
    h.git.add("spira/sp-a", "t9");
    h.run();
    assert!(
        q.queued()
            .iter()
            .any(|j| j.branch == "spira/sp-a" && j.tip == "t9"),
        "{}",
        q.queued().len()
    );
}

#[test_id(t8konlw)]
#[test]
fn a_verdict_elsewhere_in_the_repo_lifts_the_unjudged_stop_on_the_next_pass() {
    let h = h_with_unjudged_incident();
    let q = crate::gateq::GateQueue::new(&h.s.run);
    verdict_on_sp_b(&h, 0, PASS_OUT);
    assert!(h.lc.holds.borrow().is_empty());
    h.run();
    assert!(
        q.queued()
            .iter()
            .any(|j| j.branch == "spira/sp-a" && j.tip == "t1"),
        "{:?}",
        q.queued().len()
    );
}

#[test_id(tnkboen)]
#[test]
fn unjudged_beads_with_one_reason_share_one_incident_reference() {
    let mut h = h_worker(LandMode::Queue);
    h.s.noverdict_max = 1;
    let deny = "gate: VERDICT=NO_VERDICT reason=deny-list branch=b repo=spira suite=- (x)\n";
    for id in ["sp-a", "sp-b", "sp-c", "sp-d", "sp-e"] {
        h.closed(id, "t1");
        file_verdict(&h, id, "t1", 75, deny);
        h.run();
    }
    h.closed("sp-f", "t1");
    file_verdict(
        &h,
        "sp-f",
        "t1",
        75,
        "gate: VERDICT=NO_VERDICT reason=deadline branch=b repo=spira suite=- (x)\n",
    );
    h.run();
    let calls = h.lib.calls.borrow().clone();
    let refs: Vec<&str> = calls
        .iter()
        .filter(|c| c.starts_with("incident "))
        .filter_map(|c| c.split(' ').nth(3))
        .collect();
    assert_eq!(
        refs,
        ["gate-unjudged:spira:deny-list"; 5]
            .iter()
            .copied()
            .chain(["gate-unjudged:spira:deadline"])
            .collect::<Vec<_>>(),
        "{calls:?}"
    );
    assert!(h.lc.holds.borrow().is_empty());
    for id in ["sp-a", "sp-b", "sp-c", "sp-d", "sp-e", "sp-f"] {
        assert!(
            h.logged(&format!(
                "CHECK6 {id}: spira/{id} at t1 not gated again until"
            )),
            "{id}"
        );
    }
    let bodies: Vec<&String> = calls
        .iter()
        .filter(|c| c.starts_with("incident "))
        .collect();
    for (call, id) in bodies
        .iter()
        .zip(["sp-a", "sp-b", "sp-c", "sp-d", "sp-e", "sp-f"])
    {
        assert!(call.contains(id), "the filing body names its bead: {call}");
    }
}

#[test_id(tafh2md)]
#[test]
fn an_inline_gate_is_not_run_while_the_tip_is_backing_off() {
    let mut h = H::new(LandMode::Queue);
    h.s.gate_worker = false;
    h.closed("sp-a", "t1");
    h.tools.gates.borrow_mut().insert(
        "spira/sp-a".into(),
        (
            75,
            "gate: VERDICT=NO_VERDICT reason=deadline branch=b repo=spira suite=-\n".into(),
        ),
    );
    h.run();
    assert_eq!(h.tools.gate_calls.borrow().len(), 1);
    h.run();
    assert_eq!(
        h.tools.gate_calls.borrow().len(),
        1,
        "inside the backoff the gate does not run"
    );
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    h.run();
    assert_eq!(h.tools.gate_calls.borrow().len(), 2);
}

#[test_id(t1rlrs7)]
#[test]
fn a_filed_pass_certifies() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    file_verdict(&h, "sp-a", "t1", 0, "gate: VERDICT=PASS\n");
    h.run();
    assert!(h.tools.gate_calls.borrow().is_empty());
}

#[test_id(td80qm1)]
#[test]
fn a_filed_fail_is_the_branchs_and_reopens_it() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    file_verdict(
        &h,
        "sp-a",
        "t1",
        1,
        "gate: VERDICT=FAIL reason=suite-red branch=b repo=spira suite=test-x.sh\n",
    );
    h.run();
    assert!(h.lib.has("reopen sp-a cert-gate-red"));
}

#[test_id(t7kodua)]
#[test]
fn a_filed_no_verdict_is_nobodys_and_charges_nothing() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    file_verdict(
        &h,
        "sp-a",
        "t1",
        75,
        "gate: VERDICT=NO_VERDICT reason=gate-did-not-start\n",
    );
    h.run();
    assert!(h
        .lib
        .has("noverdict sp-a spira gate-did-not-start NO_VERDICT"));
    assert!(!h.lib.has("reopen"));
    assert!(!h.lib.has("RED"));
}

#[test_id(tyfnb8d)]
#[test]
fn a_filed_base_fail_holds_the_branch_and_files_the_bases_own_red() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    file_verdict(&h, "sp-a", "t1", 76, "--- base\ntest-x.sh RED\ngate: VERDICT=BASE_FAIL reason=base-red branch=b repo=spira suite=test-x.sh\n");
    h.run();
    assert_eq!(h.lib.count("incident "), 1);
    assert!(!h.lib.has("reopen"));
    assert!(!h.lib.has("RED"));
}

#[test_id(te1zixj)]
#[test]
fn a_verdict_for_a_tree_the_branch_no_longer_has_is_not_applied() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t2");
    file_verdict(&h, "sp-a", "t1", 0, "gate: VERDICT=PASS\n");
    h.run();
    assert!(!h.lib.has("CERTIFIED"));
}

#[test_id(tdn5gir)]
#[test]
fn a_claimed_gate_worker_row_leaves_a_submitted_bead_untouched() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    q.enqueue(&crate::gateq::Job::new(
        "spira",
        "spira/sp-a",
        "sp-a",
        "t1",
        false,
    ))
    .unwrap();
    q.claim(0).unwrap();
    h.run();
    assert!(
        !h.lib.has("reopen") && !h.lib.has("CERTIFIED") && !h.lib.has("noverdict"),
        "{:?}",
        h.lib.calls.borrow()
    );
    assert!(
        q.queued().is_empty(),
        "the claimed gate is still the worker's"
    );
}

#[test_id(tl0isib)]
#[test]
fn a_gate_worker_row_with_no_outcome_is_not_a_verdict() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    file_verdict(&h, "sp-a", "t1", 137, "");
    h.run();
    assert!(!h.lib.has("reopen"), "{:?}", h.lib.calls.borrow());
    assert!(
        h.lc.certified.borrow().is_empty(),
        "{:?}",
        h.lc.certified.borrow()
    );
    assert!(!h.logged("is in — applying it"));
    assert_eq!(
        crate::gateq::GateQueue::new(&h.s.run).queued().len(),
        1,
        "the tip is gated again"
    );
}

#[test_id(tscl58l)]
#[test]
fn a_gate_worker_row_with_pass_certifies_and_one_with_fail_and_a_reason_reworks() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.closed("sp-b", "t2");
    file_verdict(&h, "sp-a", "t1", 0, "gate: VERDICT=PASS\n");
    file_verdict(
        &h,
        "sp-b",
        "t2",
        1,
        "gate: VERDICT=FAIL reason=suite-red branch=b repo=spira suite=test-x.sh\n",
    );
    h.run();
    assert!(
        h.lc.certified.borrow().iter().any(|c| c == "sp-a t1 pass"),
        "{:?}",
        h.lc.certified.borrow()
    );
    assert!(
        h.lib.has("reopen sp-b cert-gate-red"),
        "{:?}",
        h.lib.calls.borrow()
    );
}

#[test_id(tew9bc1)]
#[test]
fn a_member_a_round_holds_has_no_gate_queued() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.bead("sp-a", "IN_DELIVERY", &[]);
    h.beads.batched.borrow_mut().insert("sp-a".into());
    h.run();
    h.run();
    let q = crate::gateq::GateQueue::new(&h.s.run);
    assert!(
        q.queued().is_empty(),
        "no gate beside the round: {:?}",
        h.out.lines()
    );
    assert!(
        h.logged("sp-a: spira/sp-a is held by a round — its gate is withdrawn (nothing queued)"),
        "{:?}",
        h.out.lines()
    );
    assert!(!h.lib.has("CERTIFIED") && !h.lib.has("reopen"));
}

#[test_id(tc4rc40)]
#[test]
fn a_queued_gate_is_dropped_when_a_round_takes_its_member() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.run();
    let q = crate::gateq::GateQueue::new(&h.s.run);
    assert_eq!(q.queued().len(), 1, "an item no round took keeps its gate");
    h.beads.batched.borrow_mut().insert("sp-a".into());
    h.run();
    assert!(q.queued().is_empty(), "{:?}", h.out.lines());
    assert!(q.peek_done("spira", "spira/sp-a", "t1").is_none());
    assert!(h.logged("dropped queued job"), "{:?}", h.out.lines());
}

#[test_id(twp3jbs)]
#[test]
fn a_running_gate_is_cancelled_when_a_round_takes_its_member() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    q.enqueue(&crate::gateq::Job::new(
        "spira",
        "spira/sp-a",
        "sp-a",
        "t1",
        false,
    ))
    .unwrap();
    q.claim_job(0, "spira", "spira/sp-a", "t1").unwrap();
    h.beads.batched.borrow_mut().insert("sp-a".into());
    h.run();
    assert_eq!(
        h.tools.cancels.borrow().len(),
        1,
        "{:?}",
        h.tools.cancels.borrow()
    );
    assert_eq!(h.tools.cancels.borrow()[0].0, "sp-a");
    h.run();
    assert_eq!(
        h.tools.cancels.borrow().len(),
        2,
        "asked again each pass while the job is claimed"
    );
    assert!(q.queued().is_empty());
}

#[test_id(tfz4jx9)]
#[test]
fn a_refused_cancel_is_logged_charges_nothing_and_is_asked_again_next_pass() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    q.enqueue(&crate::gateq::Job::new(
        "spira",
        "spira/sp-a",
        "sp-a",
        "t1",
        false,
    ))
    .unwrap();
    q.claim_job(0, "spira", "spira/sp-a", "t1").unwrap();
    h.beads.batched.borrow_mut().insert("sp-a".into());
    h.tools.cancel_rc.set(1);
    h.run();
    h.run();
    assert_eq!(h.tools.cancels.borrow().len(), 2);
    assert!(
        h.logged("cancel refused (nothing to cancel), asking again next pass"),
        "{:?}",
        h.out.lines()
    );
    assert!(
        !h.lib.has("reopen") && !h.lib.has("CERTIFIED") && !h.lib.has("noverdict"),
        "{:?}",
        h.lib.calls.borrow()
    );
}

#[test_id(tliadvt)]
#[test]
fn a_cancelled_gate_charges_its_round_held_member_nothing() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.bead("sp-a", "IN_DELIVERY", &[]);
    h.beads.batched.borrow_mut().insert("sp-a".into());
    file_verdict(
        &h,
        "sp-a",
        "t1",
        75,
        "gate: VERDICT=NO_VERDICT reason=cancelled branch=b repo=spira suite=-\n",
    );
    h.run();
    let q = crate::gateq::GateQueue::new(&h.s.run);
    assert!(
        q.peek_done("spira", "spira/sp-a", "t1").is_none(),
        "the cancelled verdict is taken"
    );
    assert!(
        !h.lib.has("reopen")
            && !h.lib.has("CERTIFIED")
            && !h.lib.has("noverdict")
            && !h.lib.has("incident"),
        "{:?}",
        h.lib.calls.borrow()
    );
    assert!(h.lc.certified.borrow().is_empty());
    assert!(q.queued().is_empty());
}

#[test_id(txuwd4n)]
#[test]
fn a_gate_cancelled_for_a_host_round_charges_its_submitted_bead_nothing() {
    let h = h_worker(LandMode::QueueLocal);
    h.closed("sp-a", "t1");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    let job = crate::gateq::Job::new("spira", "spira/sp-a", "sp-a", "t1", false).with_priority(1);
    q.enqueue(&job).unwrap();
    q.claim_job(0, "spira", "spira/sp-a", "t1").unwrap();
    q.settle(
        0,
        &crate::gateq::Done {
            job: job.clone(),
            run: GateRun::parse(
                75,
                "gate: VERDICT=NO_VERDICT reason=host-round branch=b repo=spira suite=-\n".into(),
            ),
            started_ms: 1,
            finished_ms: 2,
            gate: String::new(),
        },
    )
    .unwrap();
    h.run();
    assert!(h.logged("CHECK6 sp-a: spira/sp-a is already with gate-worker at t1"));
    assert!(
        h.lc.certified.borrow().is_empty(),
        "{:?}",
        h.lc.certified.borrow()
    );
    assert!(h.lc.holds.borrow().is_empty());
    assert!(!h.lib.has("noverdict"), "{:?}", h.lib.calls.borrow());
    assert_eq!(back_off_record(&h, "sp-a"), None);
    assert!(!spira_config::gate_death::ledger_gate_runs(&h.s.run).exists());
    assert_eq!(q.queued(), [job]);
    assert!(q.claimed(0).is_empty());
}

#[test_id(tbaqu9n)]
#[test]
fn a_provisional_member_whose_gate_went_green_keeps_its_verdict_for_the_round() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.bead("sp-a", "IN_DELIVERY", &[]);
    h.beads.batched.borrow_mut().insert("sp-a".into());
    file_verdict(&h, "sp-a", "t1", 0, "gate: VERDICT=PASS\n");
    h.run();
    let q = crate::gateq::GateQueue::new(&h.s.run);
    assert!(q.queued().is_empty());
    assert!(
        q.peek_done("spira", "spira/sp-a", "t1").is_some(),
        "the verdict stays on file"
    );
}

#[test_id(tunluia)]
#[test]
fn a_provisional_member_whose_gate_went_red_is_marked_on_its_row_once_with_the_failing_step_and_line(
) {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    h.bead("sp-a", "IN_DELIVERY", &[]);
    h.beads.batched.borrow_mut().insert("sp-a".into());
    file_verdict(&h, "sp-a", "t1", 1, "error: callers.rs:726 retires x_secs\ngate: VERDICT=FAIL reason=suites-failed branch=b repo=spira suite=test-a.sh\n");
    h.run();
    h.run();
    let reds: Vec<String> =
        h.lc.certified
            .borrow()
            .iter()
            .filter(|c| c.ends_with("red"))
            .cloned()
            .collect();
    assert_eq!(reds.len(), 1, "marked once: {reds:?}");
    assert!(
        reds[0].contains("sp-a") && reds[0].contains("t1"),
        "{reds:?}"
    );
    let evidence = h.lc.reds.borrow().clone();
    assert!(
        evidence.len() == 1
            && evidence[0].contains("step=test-a.sh")
            && evidence[0].contains("callers.rs:726"),
        "{evidence:?}"
    );
    assert!(
        crate::gateq::GateQueue::new(&h.s.run).queued().is_empty(),
        "not gated again"
    );
}

#[test_id(tmbut36)]
#[test]
fn a_member_gated_before_its_cut_is_not_gated_again_in_the_round() {
    let h = h_worker(LandMode::Queue);
    h.closed("sp-a", "t1");
    file_verdict(&h, "sp-a", "t1", 0, "gate: VERDICT=PASS\n");
    h.run();
    h.bead("sp-a", "IN_DELIVERY", &[]);
    h.beads.batched.borrow_mut().insert("sp-a".into());
    h.run();
    assert!(crate::gateq::GateQueue::new(&h.s.run).queued().is_empty());
}

const FAIL_OUT: &str = "gate: VERDICT=FAIL reason=suite-red branch=b repo=spira suite=test-x.sh\n";
const PASS_OUT: &str = "gate: VERDICT=PASS\n";
const UNJUDGED_OUT: &str =
    "gate: VERDICT=NO_VERDICT reason=deny-list branch=b repo=spira suite=- (x)\n";

fn h_with_unjudged_incident() -> H {
    let mut h = h_worker(LandMode::Queue);
    h.s.noverdict_max = 1;
    h.closed("sp-a", "t1");
    file_verdict(&h, "sp-a", "t1", 75, UNJUDGED_OUT);
    h.run();
    assert!(
        h.lib.has("incident gate-unjudged spira"),
        "{:?}",
        h.lib.calls.borrow()
    );
    assert_eq!(h.lib.count("close_incident"), 0);
    h
}

fn verdict_on_sp_b(h: &H, rc: i32, out: &str) {
    h.closed("sp-b", "t2");
    file_verdict(h, "sp-b", "t2", rc, out);
    h.run();
}

#[test_id(tphc3yi)]
#[test]
fn a_passing_verdict_closes_the_repos_gate_unjudged_incident_once() {
    let h = h_with_unjudged_incident();
    verdict_on_sp_b(&h, 0, PASS_OUT);
    assert_eq!(
        h.lib.count("close_incident"),
        1,
        "{:?}",
        h.lib.calls.borrow()
    );
    let c = h.lib.find("close_incident sp-inc1 ");
    assert!(
        c.contains("spira/sp-b") && c.contains("t2") && c.contains("pass"),
        "{c}"
    );
    h.run();
    assert_eq!(h.lib.count("close_incident"), 1);
}

#[test_id(tbssj5s)]
#[test]
fn a_failing_verdict_closes_the_repos_gate_unjudged_incident_once() {
    let h = h_with_unjudged_incident();
    verdict_on_sp_b(&h, 1, FAIL_OUT);
    assert_eq!(
        h.lib.count("close_incident"),
        1,
        "{:?}",
        h.lib.calls.borrow()
    );
    let c = h.lib.find("close_incident sp-inc1 ");
    assert!(
        c.contains("spira/sp-b") && c.contains("t2") && c.contains("fail"),
        "{c}"
    );
    h.run();
    assert_eq!(h.lib.count("close_incident"), 1);
}

#[test_id(ty48xwl)]
#[test]
fn a_verdict_in_another_repo_leaves_the_incident_open() {
    let mut h = h_with_unjudged_incident();
    h.repos.push(repo_row(&h.dir, "other", LandMode::Queue));
    let mut b = h.bead("sp-o", "closed", &[]);
    b.repo = "other".into();
    h.beads.rows.borrow_mut().insert("sp-o".into(), b);
    h.git.add("spira/sp-o", "t3");
    let q = crate::gateq::GateQueue::new(&h.s.run);
    let job = crate::gateq::Job::new("other", "spira/sp-o", "sp-o", "t3", false);
    q.enqueue(&job).unwrap();
    q.claim(0).unwrap();
    q.complete(
        0,
        &crate::gateq::Done {
            job,
            run: GateRun::parse(0, PASS_OUT.into()),
            started_ms: 1,
            finished_ms: 2,
            gate: String::new(),
        },
    )
    .unwrap();
    h.run();
    assert!(
        h.lc.certified
            .borrow()
            .iter()
            .any(|c| c.starts_with("sp-o t3")),
        "{:?}",
        h.lc.certified.borrow()
    );
    assert_eq!(
        h.lib.count("close_incident"),
        0,
        "{:?}",
        h.lib.calls.borrow()
    );
}

#[test_id(ts7010h)]
#[test]
fn a_base_fail_verdict_closes_the_repos_gate_unjudged_incident_once() {
    let h = h_with_unjudged_incident();
    verdict_on_sp_b(&h, 76, "--- base\ntest-x.sh RED\ngate: VERDICT=BASE_FAIL reason=base-red branch=b repo=spira suite=test-x.sh\n");
    assert_eq!(
        h.lib.count("close_incident"),
        1,
        "{:?}",
        h.lib.calls.borrow()
    );
    let c = h.lib.find("close_incident sp-inc1 ");
    assert!(
        c.contains("spira/sp-b") && c.contains("t2") && c.contains("base-fail"),
        "{c}"
    );
}

#[test_id(t2bpqcn)]
#[test]
fn a_no_verdict_run_never_closes_the_incident() {
    let h = h_with_unjudged_incident();
    h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    verdict_on_sp_b(&h, 75, UNJUDGED_OUT);
    assert_eq!(
        h.lib.count("close_incident"),
        0,
        "{:?}",
        h.lib.calls.borrow()
    );
}

#[test_id(t8gzh5g)]
#[test]
fn a_close_that_fails_keeps_the_incident_for_the_next_verdict() {
    let h = h_with_unjudged_incident();
    *h.lib.close_err.borrow_mut() = Some("store down".into());
    verdict_on_sp_b(&h, 0, PASS_OUT);
    assert_eq!(h.lib.count("close_incident"), 1);
    assert!(h.logged("store down"));
    *h.lib.close_err.borrow_mut() = None;
    h.closed("sp-c", "t3");
    file_verdict(&h, "sp-c", "t3", 1, FAIL_OUT);
    h.run();
    assert_eq!(
        h.lib.count("close_incident"),
        2,
        "{:?}",
        h.lib.calls.borrow()
    );
    h.run();
    assert_eq!(h.lib.count("close_incident"), 2);
}

#[test_id(tk4p892)]
#[test]
fn an_express_bead_is_queued_for_gate_worker_as_an_express_job() {
    let h = h_worker(LandMode::QueueLocal);
    h.bead("sp-x", "closed", &["express"]);
    h.git.add("spira/sp-x", "t1");
    h.bead("sp-n", "closed", &[]);
    h.git.add("spira/sp-n", "t2");
    h.run();
    let queued = crate::gateq::GateQueue::new(&h.s.run).queued();
    let express: Vec<(&str, bool)> = queued
        .iter()
        .map(|j| (j.bead.as_str(), j.express))
        .collect();
    assert!(
        express.contains(&("sp-x", true)) && express.contains(&("sp-n", false)),
        "{express:?}"
    );
}

// ──────────────────────────────────────────────────────────────────────────────
// The graph memo: a pass redoes only what moved
// ──────────────────────────────────────────────────────────────────────────────

const QUEUE_BASE: &str = "refs/remotes/origin/main";

/// A forge-queue repository with a waiting row off every live tip and three branches: one
/// with gate-worker, one held by a round, one not handed on.
fn quiet_queue() -> H {
    let mut h = H::new(LandMode::Queue);
    h.s.gate_worker = true;
    h.git
        .shas
        .borrow_mut()
        .insert(QUEUE_BASE.into(), "b00".into());
    h.closed("sp-sub", "t1");
    h.bead("sp-round", "IN_DELIVERY", &[]);
    h.git.add("spira/sp-round", "t2");
    h.beads.batched.borrow_mut().insert("sp-round".into());
    h.bead("sp-ready", "READY", &[]);
    h.git.add("spira/sp-ready", "t3");
    h.lc.waiting
        .borrow_mut()
        .push(("sp-gone".to_string(), "tw".to_string()));
    h
}

fn asked(h: &H, method: &str) -> Vec<String> {
    let prefix = format!("{method} ");
    h.git
        .calls
        .borrow()
        .iter()
        .filter_map(|c| c.strip_prefix(&prefix).map(String::from))
        .collect()
}

#[test_id(t528zfb)]
#[test]
fn a_pass_in_which_no_ref_moved_asks_git_only_to_fetch() {
    let h = quiet_queue();
    h.pass().run();
    assert!(
        !asked(&h, "content_on_base").is_empty() && !asked(&h, "is_ancestor").is_empty(),
        "{:?}",
        h.git.calls.borrow()
    );
    h.git.calls.borrow_mut().clear();
    h.pass().run();
    for method in [
        "content_on_base",
        "is_ancestor",
        "merged_spira_refs",
        "count",
    ] {
        assert_eq!(
            asked(&h, method),
            Vec::<String>::new(),
            "{method} asked again: {:?}",
            h.git.calls.borrow()
        );
    }
    assert_eq!(asked(&h, "fetch"), vec!["origin"]);
}

#[test_id(te3kcqg)]
#[test]
fn a_quiet_push_pass_checks_out_the_landing_tree_only_when_the_base_moves() {
    let h = H::new(LandMode::Push);
    h.git
        .shas
        .borrow_mut()
        .insert(QUEUE_BASE.into(), "b00".into());
    h.bead("sp-ready", "READY", &[]);
    h.git.add("spira/sp-ready", "t1");
    h.pass().run();
    assert_eq!(asked(&h, "tree_checkout_landing"), vec![QUEUE_BASE]);
    h.git.calls.borrow_mut().clear();
    h.pass().run();
    assert_eq!(asked(&h, "tree_checkout_landing"), Vec::<String>::new());
    h.git
        .shas
        .borrow_mut()
        .insert(QUEUE_BASE.into(), "b01".into());
    h.git.calls.borrow_mut().clear();
    h.pass().run();
    assert_eq!(asked(&h, "tree_checkout_landing"), vec![QUEUE_BASE]);
}

#[test_id(t7q15m9)]
#[test]
fn a_moved_base_or_tip_is_asked_again() {
    let h = quiet_queue();
    h.pass().run();
    h.git
        .shas
        .borrow_mut()
        .insert(QUEUE_BASE.into(), "b01".into());
    h.git.calls.borrow_mut().clear();
    h.pass().run();
    let mut again = asked(&h, "content_on_base");
    again.sort();
    assert_eq!(again, vec!["spira/sp-round", "spira/sp-sub"]);
    h.git
        .refs
        .borrow_mut()
        .iter_mut()
        .filter(|(b, _)| b == "spira/sp-sub")
        .for_each(|(_, t)| *t = "t1b".into());
    h.git.calls.borrow_mut().clear();
    h.pass().run();
    assert_eq!(asked(&h, "content_on_base"), vec!["spira/sp-sub"]);
}

#[test_id(togeaoc)]
#[test]
fn the_graph_memo_holds_only_what_the_pass_walked_for_mapped_repositories() {
    let h = quiet_queue();
    h.lc.waiting.borrow_mut().clear();
    let dir = h.s.run.join("landing-graph");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("spira"), "b00\ntold ancestor 1\ntold content 1\n").unwrap();
    fs::write(dir.join("unmapped"), "b00\nt1 content 1\n").unwrap();
    h.pass().run();
    let kept = fs::read_to_string(dir.join("spira")).unwrap();
    let mut lines = kept.lines();
    assert_eq!(lines.next(), Some("b00"));
    let tips: std::collections::BTreeSet<&str> =
        lines.filter_map(|l| l.split(' ').next()).collect();
    assert_eq!(tips.into_iter().collect::<Vec<_>>(), vec!["t1", "t2", "t3"]);
    let files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(files, vec!["spira"]);
}

#[test_id(tm00fxp)]
#[test]
fn a_remembered_yes_is_still_a_yes_on_the_next_pass() {
    let h = quiet_queue();
    h.git.merged.borrow_mut().insert("spira/sp-ready".into());
    h.git
        .ancestors
        .borrow_mut()
        .insert(("tg".into(), QUEUE_BASE.into()));
    *h.lc.waiting.borrow_mut() = vec![
        ("sp-ready".into(), "t3".into()),
        ("sp-gone".into(), "tg".into()),
    ];
    h.lib.content_refused.set(Some(3));
    h.pass().run();
    h.git.calls.borrow_mut().clear();
    h.pass().run();
    assert_eq!(
        h.lib.count("content_on_base sp-ready settle-landed:t3"),
        2,
        "{:?}",
        h.lib.calls.borrow()
    );
    assert_eq!(
        h.lib.count("content_on_base sp-gone settle-landed:tg"),
        2,
        "{:?}",
        h.lib.calls.borrow()
    );
    assert!(
        asked(&h, "is_ancestor").is_empty() && asked(&h, "merged_spira_refs").is_empty(),
        "{:?}",
        h.git.calls.borrow()
    );
}

#[test_id(thsmbsf)]
#[test]
fn an_answer_git_never_gave_or_gave_about_something_that_moved_is_asked_again() {
    let h = quiet_queue();
    let files = Files::new(&h.s.run);
    let graphs = Graphs::default();
    let at = Against {
        files: &files,
        git: &h.git,
        name: "spira",
        path: &h.repos[0].path,
        base_fq: QUEUE_BASE,
    };
    let asks = Cell::new(0);
    let ask = |tip: &str, still: bool, during: &dyn Fn()| {
        graphs.answer(
            at,
            tip,
            Question::Content,
            || still,
            || {
                asks.set(asks.get() + 1);
                during();
                false
            },
        )
    };
    let unanswered = || h.git.unanswered.set(h.git.unanswered.get() + 1);
    let base_moves = || {
        drop(
            h.git
                .shas
                .borrow_mut()
                .insert(QUEUE_BASE.into(), "b01".into()),
        )
    };
    let quiet = || {};
    let cases: [(&str, bool, &dyn Fn()); 3] = [
        ("unanswered", true, &unanswered),
        ("tip-moved", false, &quiet),
        ("base-moved", true, &base_moves),
    ];
    for (tip, still, during) in cases {
        let before = asks.get();
        ask(tip, still, during);
        ask(tip, true, &quiet);
        assert_eq!(asks.get(), before + 2, "{tip} was remembered");
        ask(tip, true, &quiet);
        assert_eq!(
            asks.get(),
            before + 2,
            "{tip}: a settled answer is remembered"
        );
    }
}

#[test_id(t15dn6m)]
#[test]
fn the_pr_pass_fetches_a_shared_checkout_once_and_asks_about_an_unmoved_branch_once() {
    let mut h = H::new(LandMode::Pr);
    let mut twin = h.repos[0].clone();
    twin.name = "twin".into();
    h.repos.push(twin);
    h.git
        .shas
        .borrow_mut()
        .insert(QUEUE_BASE.into(), "b00".into());
    h.closed("sp-a", "t1");
    pr_run(&h, &FakePr::default());
    assert_eq!(asked(&h, "fetch"), vec!["origin"]);
    assert_eq!(
        asked(&h, "content_on_base"),
        vec!["spira/sp-a", "spira/sp-a"],
        "once for each repository row"
    );
    h.git.calls.borrow_mut().clear();
    pr_run(&h, &FakePr::default());
    assert_eq!(asked(&h, "content_on_base"), Vec::<String>::new());
}

// ──────────────────────────────────────────────────────────────────────────────
// A gate red is judged again when the deny list in force changes
// ──────────────────────────────────────────────────────────────────────────────

const D1_ROW: &str = "disabled\ttest:t0aaaaa\tsp-other";
const D2_ROW: &str = "disabled\ttest:t0bbbbb\tsp-other";

fn judged_under(rows: &[&str]) -> String {
    let text: String = rows.iter().map(|r| format!("{r}\t9999999999\n")).collect();
    spira_config::unit_tier::DenyList::parse(&text)
        .unwrap()
        .judged_id("sp-a")
}

/// `sp-a`, unclaimed in REWORK, with a gate FAIL at `red_tip` judged under D1, its branch at `t1`.
fn h_red(red_tip: &str) -> H {
    let h = h_worker(LandMode::Queue);
    h.git.add("spira/sp-a", "t1");
    let mut b = h.bead("sp-a", "REWORK", &[]);
    b.red = Some(crate::model::JudgedRed {
        tip: red_tip.into(),
        deny: judged_under(&[D1_ROW]),
    });
    h.beads.rows.borrow_mut().insert("sp-a".into(), b);
    *h.tools.deny.borrow_mut() = vec![(D1_ROW.into(), 9_999_999_999)];
    h
}

fn change_the_registry(h: &H) {
    *h.tools.deny.borrow_mut() = vec![(D2_ROW.into(), 9_999_999_999)];
}

fn queued(h: &H) -> Vec<(String, String)> {
    crate::gateq::GateQueue::new(&h.s.run)
        .queued()
        .into_iter()
        .map(|j| (j.branch, j.tip))
        .collect()
}

fn verdict_under_d2(h: &H, rc: i32, verdict: &str) {
    file_verdict(
        h,
        "sp-a",
        "t1",
        rc,
        &format!(
            "gate: deny judged {}\ngate: VERDICT={verdict}\n",
            judged_under(&[D2_ROW])
        ),
    );
}

fn charged(h: &H) -> bool {
    h.lib.has("reopen") || h.lib.has("bump_requeue")
}

#[test_id(tgy3gys)]
#[test]
fn a_red_judged_under_a_deny_list_no_longer_in_force_is_gated_again_and_a_pass_certifies_it() {
    let h = h_red("t1");
    change_the_registry(&h);
    h.run();
    assert_eq!(
        queued(&h),
        [("spira/sp-a".to_string(), "t1".to_string())],
        "{:?}",
        h.out.lines()
    );
    assert!(
        h.lib.find("note sp-a").contains("waiting on a re-judge"),
        "{:?}",
        h.lib.calls.borrow()
    );
    verdict_under_d2(&h, 0, "PASS");
    h.run();
    assert_eq!(
        *h.lc.certified.borrow(),
        ["sp-a t1 rejudged", "sp-a t1 pass"],
        "{:?}",
        h.out.lines()
    );
    assert!(!charged(&h), "{:?}", h.lib.calls.borrow());
}

#[test_id(tp8s6hf)]
#[test]
fn a_re_judge_that_is_red_again_records_the_new_red_and_charges_nothing() {
    let h = h_red("t1");
    change_the_registry(&h);
    h.run();
    verdict_under_d2(
        &h,
        1,
        "FAIL reason=branch-red branch=spira/sp-a repo=spira suite=test-x.sh",
    );
    h.run();
    assert_eq!(
        *h.lc.rejudge_reds.borrow(),
        [format!(
            "sp-a t1 branch-red deny={}",
            judged_under(&[D2_ROW])
        )],
        "{:?}",
        h.out.lines()
    );
    assert!(
        h.lc.certified.borrow().is_empty(),
        "stays REWORK: {:?}",
        h.lc.certified.borrow()
    );
    assert!(!charged(&h), "{:?}", h.lib.calls.borrow());
}

#[test_id(tact1o5)]
#[test]
fn a_row_reaching_its_until_re_runs_the_gate_with_no_registry_write() {
    let h = h_red("t1");
    *h.tools.deny.borrow_mut() = vec![(D1_ROW.into(), 2000)];
    h.run();
    assert!(queued(&h).is_empty(), "{:?}", h.out.lines());
    h.clock.t.set(2000);
    h.run();
    assert_eq!(
        queued(&h),
        [("spira/sp-a".to_string(), "t1".to_string())],
        "{:?}",
        h.out.lines()
    );
}

#[test_id(twons0p)]
#[test]
fn nothing_is_re_run_under_the_same_list_under_a_builder_or_at_a_moved_tip() {
    let same_list = h_red("t1");
    same_list.run();
    let working = h_red("t1");
    change_the_registry(&working);
    let mut b = working.beads.rows.borrow()["sp-a"].clone();
    b.state = "WORKING".into();
    working.beads.rows.borrow_mut().insert("sp-a".into(), b);
    working.run();
    let moved = h_red("t0");
    change_the_registry(&moved);
    moved.run();
    let live = h_red("t1");
    change_the_registry(&live);
    live.procs.live.borrow_mut().insert("sp-a".into());
    live.run();
    for (why, h) in [
        ("same list", same_list),
        ("working", working),
        ("tip moved", moved),
        ("live holder", live),
    ] {
        assert!(
            queued(&h).is_empty() && h.tools.gate_calls.borrow().is_empty(),
            "{why}: {:?}",
            h.out.lines()
        );
        assert!(!h.lib.has("note"), "{why}: {:?}", h.lib.calls.borrow());
    }
}

#[test_id(tk7dx5k)]
#[test]
fn a_builder_who_claims_while_the_re_judge_runs_has_nothing_recorded_on_the_item() {
    for (rc, verdict) in [
        (0, "PASS"),
        (1, "FAIL reason=branch-red"),
        (75, "NO_VERDICT reason=deadline"),
    ] {
        let h = h_red("t1");
        change_the_registry(&h);
        h.run();
        verdict_under_d2(&h, rc, verdict);
        h.beads
            .reread
            .borrow_mut()
            .insert("sp-a".into(), "WORKING".into());
        h.run();
        assert!(
            h.lc.certified.borrow().is_empty() && h.lc.rejudge_reds.borrow().is_empty(),
            "{verdict}: {:?}",
            h.out.lines()
        );
        assert!(
            !charged(&h) && !h.lib.has("noverdict"),
            "{verdict}: {:?}",
            h.lib.calls.borrow()
        );
    }
}

#[test_id(tk8frzw)]
#[test]
fn a_re_judge_with_no_verdict_takes_the_no_verdict_path_and_backs_off() {
    let h = h_red("t1");
    change_the_registry(&h);
    h.run();
    verdict_under_d2(&h, 75, "NO_VERDICT reason=deadline");
    h.run();
    assert!(
        h.lib.has("noverdict sp-a spira deadline"),
        "{:?}",
        h.lib.calls.borrow()
    );
    assert!(
        h.lc.rejudge_reds.borrow().is_empty() && queued(&h).is_empty(),
        "{:?}",
        h.out.lines()
    );
}

#[test_id(tzrtsto)]
#[test]
fn without_a_gate_worker_the_pass_re_judges_the_red_itself() {
    let mut h = h_red("t1");
    h.s.gate_worker = false;
    change_the_registry(&h);
    h.run();
    assert_eq!(h.tools.gate_calls.borrow().len(), 1, "{:?}", h.out.lines());
    assert_eq!(
        *h.lc.certified.borrow(),
        ["sp-a t1 rejudged", "sp-a t1 pass"],
        "{:?}",
        h.out.lines()
    );
}

// ── queue.forge text-only: certified by lint ──

const TEXT_TREE: &str = "4444444444444444444444444444444444444444";

fn forge_text_tip(gate_worker: bool, paths: &[&str]) -> H {
    let mut h = H::new(LandMode::Queue);
    h.s.gate_worker = gate_worker;
    h.s.text_only = vec![".spira/product.md".into()];
    h.closed("sp-a", "t1");
    h.git
        .changed
        .borrow_mut()
        .insert("t1".into(), paths.iter().map(|p| p.to_string()).collect());
    h.git
        .shas
        .borrow_mut()
        .insert("t1^{tree}".into(), TEXT_TREE.into());
    let word = spira_config::gate_source::CERTIFIES_NOTHING;
    h.tools.gates.borrow_mut().insert(
        "spira/sp-a".into(),
        (
            75,
            format!("gate: VERDICT=NO_VERDICT reason={word} branch=b repo=spira suite=- (x)\n"),
        ),
    );
    h
}

fn tree_cert(h: &H) -> Option<gate::cert::Cert> {
    let p = gate::cert::path(&h.s.verdicts, "spira", TEXT_TREE).unwrap();
    gate::cert::certifies(&fs::read_to_string(p).ok()?, "spira", TEXT_TREE)
}

#[test_id(tbs5sgk)]
#[test]
fn under_queue_forge_a_submitted_text_only_tip_is_certified_by_lint_and_never_gated() {
    let h = forge_text_tip(false, &[".spira/product.md"]);
    h.run();
    assert!(
        h.tools.gate_calls.borrow().is_empty(),
        "{:?}",
        h.tools.gate_calls.borrow()
    );
    assert_eq!(*h.lc.certified.borrow(), ["sp-a t1 pass"]);
    assert_eq!(
        tree_cert(&h).map(|c| c.source),
        Some(gate::cert::Source::LintOnly)
    );
    assert_eq!(*h.tools.lint_calls.borrow(), ["t1"]);
}

#[test_id(t9ipxrg)]
#[test]
fn under_queue_forge_a_text_only_tip_is_not_queued_for_gate_worker_or_started_beside_others() {
    let h = forge_text_tip(true, &[".spira/product.md"]);
    h.run();
    assert!(
        crate::gateq::GateQueue::new(&h.s.run).queued().is_empty(),
        "{:?}",
        h.out.lines()
    );
    assert_eq!(*h.lc.certified.borrow(), ["sp-a t1 pass"]);

    let mut h = forge_text_tip(false, &[".spira/product.md"]);
    h.s.certify_par = 4;
    h.run();
    assert!(
        h.tools.gate_calls.borrow().is_empty(),
        "{:?}",
        h.tools.gate_calls.borrow()
    );
    assert_eq!(*h.lc.certified.borrow(), ["sp-a t1 pass"]);
}

#[test_id(t7qox75)]
#[test]
fn under_queue_forge_a_text_only_tip_whose_lint_is_red_is_reopened_and_not_certified() {
    let h = forge_text_tip(false, &[".spira/product.md"]);
    h.tools.lints.borrow_mut().insert(
        "t1".into(),
        (
            1,
            "refused: t1 failed its compile-and-lint check at x.md:1".into(),
        ),
    );
    h.run();
    assert_eq!(*h.lc.certified.borrow(), ["sp-a t1 red"]);
    assert!(tree_cert(&h).is_none());
    assert!(h.tools.gate_calls.borrow().is_empty());
    assert!(h.lib.has("reopen sp-a"), "{:?}", h.lib.calls.borrow());
    assert!(
        h.mailbox().contains("failed the compile-and-lint check"),
        "{}",
        h.mailbox()
    );
    assert!(
        !spira_config::gate_death::ledger_gate_runs(&h.s.run).exists(),
        "no gate ran, so none is recorded"
    );
}

#[test_id(tzspeb2)]
#[test]
fn under_queue_forge_a_lint_that_could_not_run_records_nothing_and_waits_out_the_back_off() {
    let h = forge_text_tip(false, &[".spira/product.md"]);
    h.tools
        .lints
        .borrow_mut()
        .insert("t1".into(), (2, "lint: the check could not run".into()));
    h.run();
    h.run();
    assert!(
        h.lc.certified.borrow().is_empty(),
        "{:?}",
        h.lc.certified.borrow()
    );
    assert!(h.tools.gate_calls.borrow().is_empty());
    assert_eq!(h.tools.lint_calls.borrow().len(), 1, "{:?}", h.out.lines());
}

#[test_id(tzqax9z)]
#[test]
fn under_queue_forge_a_tip_with_one_path_off_the_text_list_is_gated() {
    let h = forge_text_tip(false, &[".spira/product.md", "src/x.rs"]);
    h.run();
    assert_eq!(h.tools.gate_calls.borrow().len(), 1);
    assert_eq!(*h.lc.certified.borrow(), ["sp-a t1 nothing"]);
}

#[test_id(thnj8wa)]
#[test]
fn under_queue_local_the_pass_still_gates_a_text_only_tip() {
    let mut h = forge_text_tip(false, &[".spira/product.md"]);
    h.repos = vec![repo_row(&h.dir, "spira", LandMode::QueueLocal)];
    h.run();
    assert_eq!(h.tools.gate_calls.borrow().len(), 1, "{:?}", h.out.lines());
    assert!(h.lc.certified.borrow().is_empty());
}

#[test_id(toasgfi)]
#[test]
fn a_lint_that_keeps_failing_to_run_files_one_incident_and_waits_out_the_window() {
    let mut h = forge_text_tip(false, &[".spira/product.md"]);
    h.s.noverdict_max = 2;
    h.tools
        .lints
        .borrow_mut()
        .insert("t1".into(), (2, "lint: the check could not run".into()));
    for _ in 0..3 {
        h.run();
        h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
    }
    let filed = h
        .lib
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("incident lint-unrunnable "))
        .count();
    assert_eq!(filed, 1, "{:?}", h.lib.calls.borrow());
    assert_eq!(h.tools.lint_calls.borrow().len(), 2, "{:?}", h.out.lines());
}

/// A done push bead whose tip changes a file a product brief would list.
fn selected_push() -> H {
    let h = H::new(LandMode::Push);
    h.git.tree.set(true);
    h.closed("sp-a", "t1");
    h.git
        .changed
        .borrow_mut()
        .insert("t1".into(), vec!["web/cards.rs".into()]);
    h
}

#[test_id(tqmpy88)]
#[test]
fn a_selected_push_tip_the_steward_never_read_is_rebased_and_pushed() {
    let h = selected_push();
    h.run();
    assert_eq!(
        h.lib.count("rebase spira/sp-a"),
        1,
        "{:?}",
        h.lib.calls.borrow()
    );
    assert_eq!(h.lib.count("push origin landing:main"), 1);
    assert!(!h.logged("has no steward fits at this tip"));
}

// ──────────────────────────────────────────────────────────────────────────────
// A tip that changes the gate's own files is queued marked, so the gate worker keeps it gating
// through host rounds

fn gate_owned_marks(h: &H) -> Vec<(String, bool)> {
    let mut marks: Vec<(String, bool)> = crate::gateq::GateQueue::new(&h.s.run)
        .queued()
        .iter()
        .map(|j| serde_json::to_value(j).unwrap())
        .map(|j| {
            (
                j["bead"].as_str().unwrap().to_string(),
                j["gate_owned"] == true,
            )
        })
        .collect();
    marks.sort();
    marks
}

fn gate_owned_and_plain() -> H {
    let h = h_worker(LandMode::QueueLocal);
    h.lib.owned.borrow_mut().push("ci/gate.toml".into());
    *h.git.fork.borrow_mut() = Some("b0".into());
    h.git
        .shas
        .borrow_mut()
        .insert("local/main".into(), "b2".into());
    for (id, tip, path) in [("sp-g", "t1", "ci/gate.toml"), ("sp-n", "t2", "src/a.rs")] {
        h.closed(id, tip);
        h.git
            .changed
            .borrow_mut()
            .insert(tip.into(), vec![path.into()]);
    }
    h
}

#[test_id(t3700ip)]
#[test]
fn only_a_tip_that_changes_the_gates_own_files_is_queued_as_gate_owned() {
    let h = gate_owned_and_plain();
    h.run();
    assert_eq!(
        gate_owned_marks(&h),
        [("sp-g".to_string(), true), ("sp-n".to_string(), false)]
    );
}

#[test_id(tjaioq8)]
#[test]
fn only_a_job_of_a_forge_lane_repository_is_queued_as_not_using_the_host() {
    for (mode, queued_unmarked, off_host) in [
        (LandMode::Queue, false, true),
        (LandMode::Queue, true, true),
        (LandMode::QueueLocal, false, false),
    ] {
        let h = h_worker(mode.clone());
        h.closed("sp-a", "t1");
        if queued_unmarked {
            let job = crate::gateq::Job::new("spira", "spira/sp-a", "sp-a", "t1", false);
            crate::gateq::GateQueue::new(&h.s.run)
                .enqueue(&job)
                .unwrap();
        }
        h.run();
        let marks: Vec<bool> = crate::gateq::GateQueue::new(&h.s.run)
            .queued()
            .iter()
            .map(|j| serde_json::to_value(j).unwrap()["rounds_off_host"] == true)
            .collect();
        assert_eq!(marks, [off_host], "{mode:?}");
    }
}

#[test_id(t1bdsll)]
#[test]
fn a_job_queued_without_the_mark_gains_it_at_the_next_pass_and_keeps_its_place() {
    let h = gate_owned_and_plain();
    let q = crate::gateq::GateQueue::new(&h.s.run);
    let job = crate::gateq::Job::new("spira", "spira/sp-g", "sp-g", "t1", false);
    q.enqueue(&job).unwrap();
    h.run();
    assert_eq!(gate_owned_marks(&h)[0], ("sp-g".to_string(), true));
    let kept = q.queued().into_iter().find(|j| j.bead == "sp-g").unwrap();
    assert_eq!(kept.queued, job.queued);
}

#[test_id(t9tqwn4)]
#[test]
fn a_manually_held_item_is_queued_with_the_mark_and_keeps_it() {
    let h = gate_owned_and_plain();
    h.run();
    assert_eq!(gate_owned_marks(&h)[0], ("sp-g".to_string(), true));
    h.beads.rows.borrow_mut().get_mut("sp-g").unwrap().holds = vec!["manual".into()];
    h.run();
    assert_eq!(gate_owned_marks(&h)[0], ("sp-g".to_string(), true));
}

#[test_id(tbjvud3)]
#[test]
fn a_tip_whose_changed_paths_cannot_be_read_is_queued_as_gate_owned_as_the_cut_holds_it() {
    let h = gate_owned_and_plain();
    h.git.changed.borrow_mut().remove("t1");
    h.run();
    assert_eq!(gate_owned_marks(&h)[0], ("sp-g".to_string(), true));
}

// ──────────────────────────────────────────────────────────────────────────────
// A filed pass on a gate-owned change, against a landing ref that has since moved

const OWNED: &str = "ci/gate.toml";

fn owned_pass(h: &H, judged: Option<&str>) {
    h.lib.owned.borrow_mut().push(OWNED.into());
    h.closed("sp-a", "t1");
    h.git
        .shas
        .borrow_mut()
        .insert("origin/main".into(), "b2".into());
    h.git
        .changed
        .borrow_mut()
        .insert("t1".into(), vec![OWNED.into()]);
    *h.git.fork.borrow_mut() = Some("b0".into());
    let out = match judged {
        Some(c) => format!("gate: BASE={c}\ngate: VERDICT=PASS\n"),
        None => "gate: VERDICT=PASS\n".to_string(),
    };
    file_verdict(h, "sp-a", "t1", 0, &out);
}

fn lands(h: &H, paths: &[&str]) {
    h.git.between.borrow_mut().insert(
        ("b1".into(), "b2".into()),
        paths.iter().map(|p| p.to_string()).collect(),
    );
}

fn jobs_queued(h: &H) -> usize {
    crate::gateq::GateQueue::new(&h.s.run).queued().len()
}

#[test_id(t5bfzuh)]
#[test]
fn a_pass_judged_before_a_gate_owned_path_landed_does_not_certify_and_the_tip_is_gated_once_more() {
    let h = h_worker(LandMode::Queue);
    owned_pass(&h, Some("b1"));
    lands(&h, &[OWNED]);
    h.run();
    assert!(
        h.lc.certified.borrow().is_empty(),
        "{:?}",
        h.lc.certified.borrow()
    );
    assert_eq!(jobs_queued(&h), 1);
    assert!(h.logged("b1") && h.logged("b2") && h.logged(OWNED));
    h.run();
    assert_eq!(jobs_queued(&h), 1, "a second pass adds no job");
    file_verdict_on(&h, "sp-a", "t1", "b2");
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
    assert_eq!(jobs_queued(&h), 0);
}

fn file_verdict_on(h: &H, id: &str, tip: &str, base: &str) {
    let q = crate::gateq::GateQueue::new(&h.s.run);
    q.claim(0).unwrap();
    let job = q
        .claimed_job(0, "spira", &format!("spira/{id}"), tip)
        .unwrap();
    q.complete(
        0,
        &crate::gateq::Done {
            job,
            run: GateRun::parse(0, format!("gate: BASE={base}\ngate: VERDICT=PASS\n")),
            started_ms: 1,
            finished_ms: 2,
            gate: String::new(),
        },
    )
    .unwrap();
}

#[test_id(tcxrxdy)]
#[test]
fn a_landing_that_touches_no_gate_owned_path_leaves_the_pass_good() {
    let h = h_worker(LandMode::Queue);
    owned_pass(&h, Some("b1"));
    lands(&h, &["src/lib.rs"]);
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
    assert_eq!(jobs_queued(&h), 0);
}

#[test_id(tncwtoz)]
#[test]
fn a_change_to_no_gate_owned_path_certifies_on_its_pass_after_any_landing() {
    let h = h_worker(LandMode::Queue);
    owned_pass(&h, Some("b1"));
    h.git
        .changed
        .borrow_mut()
        .insert("t1".into(), vec!["src/a.rs".into()]);
    lands(&h, &[OWNED]);
    h.run();
    assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass"]);
    assert_eq!(jobs_queued(&h), 0);
}

#[test_id(t3vbezz)]
#[test]
fn a_pass_with_no_recorded_commit_does_not_certify_a_gate_owned_change() {
    let h = h_worker(LandMode::Queue);
    owned_pass(&h, None);
    h.run();
    assert!(h.lc.certified.borrow().is_empty());
    assert_eq!(jobs_queued(&h), 1);
}

#[test_id(tow293h)]
#[test]
fn a_pass_whose_commit_cannot_be_compared_does_not_certify_a_gate_owned_change() {
    let h = h_worker(LandMode::Queue);
    owned_pass(&h, Some("b1"));
    h.run();
    assert!(h.lc.certified.borrow().is_empty());
    assert_eq!(jobs_queued(&h), 1);
}

#[test_id(tdi2m0x)]
#[test]
fn a_fail_on_a_gate_owned_change_is_applied_whatever_the_landing_ref_did() {
    let h = h_worker(LandMode::Queue);
    h.lib.owned.borrow_mut().push(OWNED.into());
    h.closed("sp-a", "t1");
    h.git
        .shas
        .borrow_mut()
        .insert("origin/main".into(), "b2".into());
    h.git
        .changed
        .borrow_mut()
        .insert("t1".into(), vec![OWNED.into()]);
    lands(&h, &[OWNED]);
    file_verdict(
        &h,
        "sp-a",
        "t1",
        1,
        "gate: BASE=b1\ngate: VERDICT=FAIL reason=suite-red branch=b repo=spira suite=x\n",
    );
    h.run();
    assert!(
        h.lib.has("reopen sp-a cert-gate-red"),
        "{:?}",
        h.lib.calls.borrow()
    );
    assert_eq!(jobs_queued(&h), 0);
}

#[test_id(tzzzzz1)]
#[test]
fn a_gate_owned_pass_that_would_certify_does_not_when_the_tip_moved_the_item_left_or_a_hold_blocks_it(
) {
    let moved = h_worker(LandMode::Queue);
    owned_pass(&moved, Some("b2"));
    moved
        .git
        .refs
        .borrow_mut()
        .retain(|(b, _)| b != "spira/sp-a");
    moved.git.add("spira/sp-a", "t2");
    moved.run();
    assert!(moved.lc.certified.borrow().is_empty());

    let left = h_worker(LandMode::Queue);
    owned_pass(&left, Some("b2"));
    left.bead("sp-a", "IN_DELIVERY", &[]);
    left.run();
    assert!(left.lc.certified.borrow().is_empty());

    let held = h_worker(LandMode::Queue);
    owned_pass(&held, Some("b2"));
    held_submitted(&held, &["wait"]);
    held.run();
    assert!(held.lc.certified.borrow().is_empty());
}

#[test_id(tzzzzz2)]
#[test]
fn a_gate_owned_no_verdict_leaves_the_item_submitted_and_a_merge_base_git_cannot_give_sets_the_pass_aside(
) {
    let h = h_worker(LandMode::Queue);
    owned_pass(&h, Some("b2"));
    *h.git.fork.borrow_mut() = None;
    h.run();
    assert!(h.lc.certified.borrow().is_empty());
    assert_eq!(jobs_queued(&h), 1);

    let nv = h_worker(LandMode::Queue);
    nv.lib.owned.borrow_mut().push(OWNED.into());
    nv.closed("sp-a", "t1");
    file_verdict(
        &nv,
        "sp-a",
        "t1",
        75,
        "gate: BASE=b1\ngate: VERDICT=NO_VERDICT reason=infra\n",
    );
    nv.run();
    assert!(!nv.lc.certified.borrow().iter().any(|c| c.ends_with("pass")));
    assert!(!nv.lib.has("reopen"));
}

// ──────────────────────────────────────────────────────────────────────────────
// The test code reviewer beside the gate
// ──────────────────────────────────────────────────────────────────────────────

mod review {
    use super::*;
    use gate::test_review::pack::Reviewed;
    use gate::test_review::record::{Back, EndedBy, Record, State};

    const RED: &str = "gate: VERDICT=FAIL reason=suite-red branch=b repo=spira suite=test-x.sh\n";

    fn armed() -> H {
        let mut h = H::new(LandMode::Queue);
        h.s.gate_worker = false;
        h.s.test_review_armed = true;
        h.closed("sp-a", "t1");
        h
    }

    fn rec(state: State, sent_back: bool) -> Record {
        let mut r = Record::running(
            "sp-a",
            "t1",
            1000,
            90,
            vec![Reviewed {
                id: "tnew0001".into(),
                file: "krate/tests/it.rs".into(),
                new: true,
            }],
        );
        r.begin_ask(1000);
        if state == State::Ended {
            r.state = State::Ended;
            r.ended_by = Some(EndedBy::Session);
            r.verdict = if sent_back { "send-back" } else { "clean" }.into();
        }
        if sent_back {
            r.send_backs = vec![Back {
                file: "krate/tests/it.rs".into(),
                line: 10,
                test_id: "tnew0001".into(),
                question: 3,
                evidence: "reads the real clock where krate has a Clock port".into(),
            }];
        }
        r
    }

    fn review_is(h: &H, r: Record) {
        h.tools.reviews.borrow_mut().insert("sp-a t1".into(), r);
    }

    fn gate_says(h: &H, rc: i32, out: &str) {
        h.tools
            .gates
            .borrow_mut()
            .insert("spira/sp-a".into(), (rc, out.into()));
    }

    fn reopens(h: &H) -> Vec<String> {
        h.lib
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("reopen "))
            .cloned()
            .collect()
    }

    #[test_id(t5nq0za)]
    #[test]
    fn a_fail_after_the_review_ended_returns_the_item_once_at_once_with_the_red_and_the_send_back()
    {
        let h = armed();
        review_is(&h, rec(State::Ended, true));
        gate_says(&h, 1, RED);
        h.run();
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].starts_with("reopen sp-a cert-gate-red "), "{}", r[0]);
        assert!(
            r[0].contains("Failed step")
                || r[0].contains("suite-red")
                || r[0].contains("test-x.sh"),
            "{}",
            r[0]
        );
        assert!(
            r[0].contains(
                "Send-back: krate/tests/it.rs:10 test tnew0001 question 3 — reads the real clock"
            ),
            "{}",
            r[0]
        );
        assert!(
            h.tools.review_waits.borrow().is_empty(),
            "an ended review is not waited for"
        );
        assert!(!h.lc.certified.borrow().iter().any(|c| c.ends_with(" pass")));
    }

    #[test_id(tzdc8wb)]
    #[test]
    fn a_pass_with_a_send_back_ended_before_it_returns_the_item_with_the_send_back_alone() {
        let h = armed();
        review_is(&h, rec(State::Ended, true));
        h.run();
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(
            r[0].starts_with("reopen sp-a cert-test-review-red "),
            "{}",
            r[0]
        );
        assert!(
            r[0].contains("Send-back: krate/tests/it.rs:10 test tnew0001 question 3"),
            "{}",
            r[0]
        );
        assert!(!r[0].contains("Failed step"), "{}", r[0]);
        assert!(
            h.lc.certified.borrow().is_empty(),
            "{:?}",
            h.lc.certified.borrow()
        );
    }

    #[test_id(t9yk3md)]
    #[test]
    fn a_pass_with_a_clean_review_certifies_as_it_does_with_the_reviewer_off() {
        let h = armed();
        review_is(&h, rec(State::Ended, false));
        h.run();
        let off = {
            let mut o = H::new(LandMode::Queue);
            o.s.gate_worker = false;
            o.closed("sp-a", "t1");
            o.run();
            o
        };
        assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass".to_string()]);
        assert_eq!(*h.lc.certified.borrow(), *off.lc.certified.borrow());
        assert!(reopens(&h).is_empty());
        assert_eq!(h.clock.t.get(), off.clock.t.get());
    }

    #[test_id(t1wlu5r)]
    #[test]
    fn a_pass_while_the_review_runs_waits_for_it_and_returns_the_item_when_it_sends_back() {
        let h = armed();
        review_is(&h, rec(State::Running, false));
        *h.tools.review_ends_with.borrow_mut() = Some(rec(State::Ended, true));
        h.run();
        assert_eq!(*h.tools.review_waits.borrow(), vec![1151]);
        assert!(h.lc.certified.borrow().is_empty());
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].contains("Send-back: krate/tests/it.rs:10"), "{}", r[0]);
    }

    #[test_id(tn0v3rd)]
    #[test]
    fn a_pass_while_the_last_session_never_answers_runs_returns_the_item_with_no_verdict() {
        let h = armed();
        let mut last = rec(State::Running, false);
        last.sessions = 3;
        review_is(&h, last);
        h.run();
        assert_eq!(
            *h.tools.review_ended.borrow(),
            vec![("sp-a".to_string(), EndedBy::Died)]
        );
        assert!(h.lc.certified.borrow().is_empty());
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].contains("the test review gave no verdict"), "{}", r[0]);
    }

    #[test_id(tefr47x)]
    #[test]
    fn a_fail_while_the_review_runs_waits_and_returns_once_with_both_when_the_review_ends() {
        let h = armed();
        review_is(&h, rec(State::Running, false));
        *h.tools.review_ends_with.borrow_mut() = Some(rec(State::Ended, true));
        gate_says(&h, 1, RED);
        h.run();
        assert_eq!(
            *h.tools.review_waits.borrow(),
            vec![1151],
            "waits until the ask is dead"
        );
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(
            r[0].contains("Send-back: krate/tests/it.rs:10") && r[0].contains("suite-red"),
            "{}",
            r[0]
        );
        assert!(h.tools.review_ended.borrow().is_empty());
    }

    #[test_id(tfm2a96)]
    #[test]
    fn a_fail_while_a_review_that_never_answers_runs_returns_once_it_is_dead_with_the_red_alone() {
        let h = armed();
        review_is(&h, rec(State::Running, false));
        gate_says(&h, 1, RED);
        h.run();
        assert_eq!(*h.tools.review_waits.borrow(), vec![1151]);
        assert_eq!(
            *h.tools.review_ended.borrow(),
            vec![("sp-a".to_string(), EndedBy::Died)]
        );
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(!r[0].contains("Send-back"), "{}", r[0]);
    }

    #[test_id(tprp4lp)]
    #[test]
    fn a_wait_follows_the_review_from_its_preparation_into_its_ask_and_a_death_returns_nothing() {
        let h = armed();
        let mut preparing = rec(State::Running, false);
        preparing.asks.clear();
        preparing.preparations.clear();
        let mut asking = preparing.clone();
        asking.begin_ask(1140);
        review_is(&h, preparing);
        *h.tools.review_ends_with.borrow_mut() = Some(asking);
        h.run();
        assert_eq!(*h.tools.review_waits.borrow(), vec![1151, 1291]);
        assert_eq!(
            *h.tools.review_ended.borrow(),
            vec![("sp-a".to_string(), EndedBy::Died)]
        );
        assert!(reopens(&h).is_empty(), "{:?}", reopens(&h));
        assert!(h.lc.certified.borrow().is_empty());
    }

    #[test_id(tprp5fw)]
    #[test]
    fn a_fail_filed_while_a_review_is_still_preparing_past_the_cutoff_waits_for_it() {
        let mut h = H::new(LandMode::Queue);
        h.s.test_review_armed = true;
        h.s.gate_worker = true;
        h.closed("sp-a", "t1");
        let mut preparing = rec(State::Running, false);
        preparing.asks.clear();
        review_is(&h, preparing);
        h.clock.t.set(1100);
        file_verdict(&h, "sp-a", "t1", 1, RED);
        h.run();
        assert!(reopens(&h).is_empty(), "{:?}", reopens(&h));
        assert!(h.tools.review_ended.borrow().is_empty());
    }

    #[test_id(tq6hs0n)]
    #[test]
    fn a_no_verdict_keeps_the_review_and_the_fail_after_it_on_the_same_tip_joins_it() {
        let h = armed();
        review_is(&h, rec(State::Ended, true));
        gate_says(
            &h,
            75,
            "gate: VERDICT=NO_VERDICT reason=deadline branch=b repo=spira suite=-\n",
        );
        h.run();
        assert!(
            reopens(&h).is_empty(),
            "a no-verdict returns nothing: {:?}",
            reopens(&h)
        );
        assert!(h.tools.review_look("sp-a", "t1").is_some());
        h.clock.t.set(h.clock.t.get() + h.s.gate_backoff as u64 + 1);
        gate_says(&h, 1, RED);
        h.run();
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].contains("Send-back: krate/tests/it.rs:10"), "{}", r[0]);
        assert_eq!(
            h.tools.review_starts.borrow().len(),
            2,
            "each gate run offers a start; the review keeps one session per tip"
        );
    }

    #[test_id(tj0cx8e)]
    #[test]
    fn with_the_reviewer_off_no_session_starts_and_a_stored_review_changes_nothing() {
        let mut h = armed();
        h.s.test_review_armed = false;
        review_is(&h, rec(State::Ended, true));
        h.run();
        assert!(h.tools.review_starts.borrow().is_empty());
        assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass".to_string()]);
        assert!(reopens(&h).is_empty());
    }

    #[test_id(tr9ve3k)]
    #[test]
    fn the_session_starts_with_the_gate_run_of_the_tip() {
        let h = armed();
        h.run();
        assert_eq!(*h.tools.review_starts.borrow(), vec!["sp-a t1".to_string()]);
        assert_eq!(h.tools.gate_calls.borrow().len(), 1);
    }

    #[test_id(tn4sy7q)]
    #[test]
    fn a_fail_filed_by_gate_worker_is_kept_while_the_review_runs_and_applied_after_it_ends() {
        let mut h = H::new(LandMode::Queue);
        h.s.test_review_armed = true;
        h.s.gate_worker = true;
        h.closed("sp-a", "t1");
        review_is(&h, rec(State::Running, false));
        file_verdict(&h, "sp-a", "t1", 1, RED);
        h.run();
        assert!(reopens(&h).is_empty(), "{:?}", reopens(&h));
        assert!(crate::gateq::GateQueue::new(&h.s.run)
            .peek_done("spira", "spira/sp-a", "t1")
            .is_some());
        review_is(&h, rec(State::Ended, true));
        h.run();
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].contains("Send-back: krate/tests/it.rs:10"), "{}", r[0]);
    }

    #[test_id(tx1ap5u)]
    #[test]
    fn a_fail_filed_by_gate_worker_past_a_dead_review_is_applied_and_the_review_ended() {
        let mut h = H::new(LandMode::Queue);
        h.s.test_review_armed = true;
        h.s.gate_worker = true;
        h.closed("sp-a", "t1");
        review_is(&h, rec(State::Running, false));
        h.clock.t.set(1151);
        file_verdict(&h, "sp-a", "t1", 1, RED);
        h.run();
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(!r[0].contains("Send-back"));
        assert_eq!(
            *h.tools.review_ended.borrow(),
            vec![("sp-a".to_string(), EndedBy::Died)]
        );
    }

    use gate::ports::{RefuteCall, Refuted};
    use spira_config::test_review_ledger as ledger;

    fn refutes(h: &H, tip: &str) {
        ledger::put_refutation(
            &h.s.run,
            &ledger::Refutation {
                bead: "sp-a".into(),
                test_id: "tnew0001".into(),
                question: 3,
                text: "the port is injected, see line 4".into(),
                tip: tip.into(),
                at: 1,
            },
        )
        .unwrap();
    }

    fn rules(h: &H, call: RefuteCall) {
        *h.tools.ruling.borrow_mut() = Some(Refuted {
            call,
            evidence: "line 4 takes the clock as a parameter".into(),
        });
    }

    fn passed_with_send_back() -> Record {
        let mut r = rec(State::Ended, true);
        r.gate_passed = true;
        r
    }

    #[test_id(t4njqz3)]
    #[test]
    fn a_refutation_at_a_new_tip_asks_the_judge_once_with_the_send_back_and_the_refutation() {
        let h = armed();
        review_is(&h, rec(State::Ended, true));
        refutes(&h, "t0");
        rules(&h, RefuteCall::Disagree);
        h.run();
        let asks = h.tools.ruling_asks.borrow();
        assert_eq!(asks.len(), 1, "{asks:?}");
        assert!(
            asks[0].contains("reads the real clock where krate has a Clock port")
                && asks[0].contains("the port is injected, see line 4"),
            "{}",
            asks[0]
        );
    }

    #[test_id(tbcazj8)]
    #[test]
    fn at_a_new_tip_agree_turns_the_repeated_send_back_into_a_note_and_the_gate_pass_certifies() {
        let h = armed();
        review_is(&h, rec(State::Ended, true));
        refutes(&h, "t0");
        rules(&h, RefuteCall::Agree);
        h.run();
        assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass".to_string()]);
        assert!(reopens(&h).is_empty(), "{:?}", reopens(&h));
        assert_eq!(h.tools.wrong_counted.get(), 1);
        assert!(h.lib.has("note sp-a The gate judge agreed"));
        assert_eq!(
            ledger::refutation(&h.s.run, "sp-a"),
            None,
            "the refutation is spent"
        );
    }

    #[test_id(t4itchx)]
    #[test]
    fn at_a_new_tip_disagree_returns_the_item_with_the_send_back_and_the_judges_evidence() {
        let h = armed();
        review_is(&h, rec(State::Ended, true));
        refutes(&h, "t0");
        rules(&h, RefuteCall::Disagree);
        h.run();
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(
            r[0].contains("Send-back: krate/tests/it.rs:10")
                && r[0].contains("the gate judge disagreed — line 4 takes the clock"),
            "{}",
            r[0]
        );
        assert_eq!(h.tools.wrong_counted.get(), 0);
        assert!(h.lc.certified.borrow().is_empty());
    }

    #[test_id(thg1x2h)]
    #[test]
    fn a_judge_that_misses_its_deadline_is_no_ruling_the_send_back_stands_and_nothing_is_counted_wrong(
    ) {
        let h = armed();
        review_is(&h, rec(State::Ended, true));
        refutes(&h, "t0");
        h.run();
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].contains("Refutation: no ruling"), "{}", r[0]);
        assert_eq!(h.tools.wrong_counted.get(), 0);
        assert!(ledger::standing(&h.s.run).wrong_in_window.is_empty());
    }

    #[test_id(tdym8in)]
    #[test]
    fn a_refutation_of_another_test_leaves_the_review_to_the_ordinary_join_and_asks_nothing() {
        let h = armed();
        review_is(&h, rec(State::Ended, true));
        ledger::put_refutation(
            &h.s.run,
            &ledger::Refutation {
                bead: "sp-a".into(),
                test_id: "tother01".into(),
                question: 1,
                text: "x".into(),
                tip: "t0".into(),
                at: 1,
            },
        )
        .unwrap();
        h.run();
        assert!(h.tools.ruling_asks.borrow().is_empty());
        assert_eq!(reopens(&h).len(), 1);
    }

    #[test_id(tn2sypz)]
    #[test]
    fn a_same_tip_refutation_after_a_gate_pass_runs_no_gate_and_no_review_and_asks_the_judge() {
        let h = armed();
        review_is(&h, passed_with_send_back());
        refutes(&h, "t1");
        rules(&h, RefuteCall::Agree);
        h.run();
        assert!(h.tools.gate_calls.borrow().is_empty(), "no gate run");
        assert!(
            h.tools.review_starts.borrow().is_empty(),
            "no review session"
        );
        assert_eq!(h.tools.ruling_asks.borrow().len(), 1);
        assert_eq!(*h.lc.certified.borrow(), vec!["sp-a t1 pass".to_string()]);
        assert_eq!(h.tools.wrong_counted.get(), 1);
        assert_eq!(ledger::standing(&h.s.run).send_backs, 0);
    }

    #[test_id(t7mfhuj)]
    #[test]
    fn a_same_tip_refutation_the_judge_disagrees_with_returns_the_item_at_that_tip_with_the_evidence(
    ) {
        let h = armed();
        review_is(&h, passed_with_send_back());
        refutes(&h, "t1");
        rules(&h, RefuteCall::Disagree);
        h.run();
        assert!(h.tools.gate_calls.borrow().is_empty());
        let r = reopens(&h);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(
            r[0].contains("the gate judge disagreed — line 4") && r[0].contains("Send-back:"),
            "{}",
            r[0]
        );
        assert!(h.lc.certified.borrow().is_empty());
    }

    #[test_id(t3jqfq2)]
    #[test]
    fn a_same_tip_refutation_with_no_recorded_gate_pass_takes_the_gate_as_before() {
        let h = armed();
        review_is(&h, rec(State::Ended, true));
        refutes(&h, "t1");
        rules(&h, RefuteCall::Agree);
        h.run();
        assert_eq!(
            h.tools.gate_calls.borrow().len(),
            1,
            "the gate runs the tip"
        );
    }

    fn near_the_line(h: &H) {
        let mut all: Vec<ledger::SentBack> = (1..=49)
            .map(|n| ledger::SentBack {
                bead: "sp-old".into(),
                tip: "t0".into(),
                file: "k/tests/it.rs".into(),
                line: n,
                test_id: format!("told{n:04}"),
                question: 3,
            })
            .collect();
        all.push(ledger::SentBack {
            bead: "sp-a".into(),
            tip: "t1".into(),
            file: "krate/tests/it.rs".into(),
            line: 10,
            test_id: "tnew0001".into(),
            question: 3,
        });
        ledger::note_send_backs(&h.s.run, &all).unwrap();
        for n in 1..=10 {
            ledger::note_wrong(
                &h.s.run,
                &ledger::Wrong {
                    bead: "sp-old".into(),
                    file: "k/tests/it.rs".into(),
                    line: n,
                    test_id: format!("told{n:04}"),
                    question: 3,
                    refutation: format!("refutation {n}"),
                    evidence: format!("evidence {n}"),
                },
            )
            .unwrap();
        }
    }

    #[test_id(thtfxre)]
    #[test]
    fn the_eleventh_wrong_send_back_of_the_first_fifty_raises_one_ask_and_leaves_the_key_alone() {
        let h = armed();
        near_the_line(&h);
        review_is(&h, rec(State::Ended, true));
        refutes(&h, "t0");
        rules(&h, RefuteCall::Agree);
        h.run();
        assert_eq!(h.lib.count("retire-ask"), 1, "{:?}", h.lib.calls.borrow());
        let ask = h.lib.find("retire-ask");
        assert!(
            ask.contains("| retire |")
                && ask.contains("evidence 10")
                && ask.contains("sp-a krate/tests/it.rs:10 test tnew0001 question 3")
                && ask.contains("the port is injected, see line 4")
                && ask.contains("line 4 takes the clock as a parameter"),
            "{ask}"
        );
        assert_eq!(ask.matches("\n- sp-").count(), 11, "{ask}");
        assert!(h.s.test_review_armed);
        assert!(!h.lib.has("disarm") && !h.lib.has("removal"));
    }

    #[test_id(tej7b3s)]
    #[test]
    fn a_further_agree_raises_no_second_ask() {
        let h = armed();
        near_the_line(&h);
        review_is(&h, rec(State::Ended, true));
        refutes(&h, "t0");
        rules(&h, RefuteCall::Agree);
        h.run();
        let mut again = rec(State::Ended, true);
        again.tip = "t2".into();
        h.tools.reviews.borrow_mut().insert("sp-a t2".into(), again);
        ledger::note_send_backs(
            &h.s.run,
            &[ledger::SentBack {
                bead: "sp-a".into(),
                tip: "t2".into(),
                file: "krate/tests/it.rs".into(),
                line: 10,
                test_id: "tnew0001".into(),
                question: 3,
            }],
        )
        .unwrap();
        let wrong = ledger::Wrong {
            bead: "sp-a".into(),
            file: "krate/tests/it.rs".into(),
            line: 10,
            test_id: "tnew0001".into(),
            question: 3,
            refutation: "again".into(),
            evidence: "again".into(),
        };
        assert_eq!(ledger::note_wrong(&h.s.run, &wrong).unwrap(), None);
        assert_eq!(h.lib.count("retire-ask"), 1);
    }

    fn asked_and_answered(answer: bool) -> H {
        let h = armed();
        near_the_line(&h);
        review_is(&h, rec(State::Ended, true));
        refutes(&h, "t0");
        rules(&h, RefuteCall::Agree);
        h.run();
        h.lc.answers
            .borrow_mut()
            .insert(crate::refute::SUBJECT.into(), answer);
        h.run();
        h
    }

    #[test_id(tdxwr3z)]
    #[test]
    fn his_answer_retire_sets_the_key_off_and_files_one_removal_citing_it() {
        let h = asked_and_answered(true);
        assert_eq!(h.lib.count("disarm"), 1);
        assert_eq!(h.lib.count("removal"), 1);
        assert!(h.lib.find("removal").contains(crate::refute::SUBJECT));
        h.run();
        assert_eq!((h.lib.count("disarm"), h.lib.count("removal")), (1, 1));
    }

    #[test_id(trlgilh)]
    #[test]
    fn his_answer_keep_changes_nothing_and_no_second_ask_follows() {
        let h = asked_and_answered(false);
        assert!(!h.lib.has("disarm") && !h.lib.has("removal"));
        assert_eq!(ledger::standing(&h.s.run).answered, Some(false));
        assert_eq!(h.lib.count("retire-ask"), 1);
    }

    #[test_id(t0e59cn)]
    #[test]
    fn before_his_answer_the_key_stays_and_nothing_is_filed() {
        let h = armed();
        near_the_line(&h);
        review_is(&h, rec(State::Ended, true));
        refutes(&h, "t0");
        rules(&h, RefuteCall::Agree);
        h.run();
        h.run();
        assert!(!h.lib.has("disarm") && !h.lib.has("removal"));
    }
}

#[cfg(feature = "integration")]
#[test_id(ta37flw)]
#[test]
fn halt_removing_a_batch_branch_clears_its_retained_ref_topic() {
    let broker = testkit::broker::Broker::up();
    let (dir, mut ports) = halt_setup(false);
    let repo = repo_row(&dir, "spira", LandMode::Queue);
    fs::remove_dir_all(&repo.path).unwrap();
    fs::create_dir_all(&repo.path).unwrap();
    testkit::git(&repo.path, &["init", "-q", "-b", "main"]);
    testkit::git(&repo.path, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let refs = refs_on(broker.socket());
    let git = crate::real::RealGit;
    crate::ref_moves::rewriting(&git, &refs, "spira", &repo.path, "spira/queue/old", || {
        testkit::git(&repo.path, &["branch", "spira/queue/old"])
    });
    drop(refs);
    let topic = "ref/spira/refs/heads/spira/queue/old";
    assert_eq!(broker.retained(topic).len(), 1, "positive control");

    ports.shown = vec![("spira".into(), Ok(String::new()))];
    let repos = vec![repo];
    let refs = refs_on(broker.socket());
    let cx = HaltCtx {
        files: Files::new(&dir),
        grace: 3,
        self_pid: 1,
        repos: Some(&repos),
        refs: &refs,
    };
    let (rc, out, _) = halt::halt(
        &cx,
        &HaltArgs {
            reason: "operator".into(),
            dry_run: false,
        },
        &ports,
        &git,
    );
    drop(refs);

    assert_eq!(rc, 0, "{out:?}");
    assert_eq!(broker.retained(topic), []);
}

// ──────────────────────────────────────────────────────────────────────────────
// The series the landing rules read
// ──────────────────────────────────────────────────────────────────────────────

fn watched(h: &mut H) -> spira_otel::metrics::fixture::Capture {
    let cap = spira_otel::metrics::fixture::Capture::start();
    h.sink = spira_otel::metrics::MetricsSink::new(
        Some(&cap.addr),
        "t",
        std::time::Duration::from_secs(5),
    );
    cap
}

/// The values of `name{repo="spira"}` pushed so far, once a control push has arrived behind them.
fn pushed(h: &H, cap: &spira_otel::metrics::fixture::Capture, name: &str) -> Vec<f64> {
    h.sink.push(
        &[spira_otel::metrics::Point::Gauge {
            name: "control",
            value: 1.0,
        }],
        &[],
    );
    let (arrived, all) = cap.wait_until(
        |all| all.iter().any(|s| s.name == "control"),
        std::time::Duration::from_secs(30),
    );
    assert!(arrived, "{all:?}");
    all.iter()
        .filter(|s| s.name == name)
        .inspect(|s| assert_eq!(s.labels.get("repo").map(String::as_str), Some("spira")))
        .map(|s| s.value)
        .collect()
}

#[test_id(tc3fmd9)]
#[test]
fn the_oldest_submitted_item_with_no_gate_is_pushed_as_the_ungated_time_else_zero() {
    let mut h = h_worker(LandMode::Queue);
    let cap = watched(&mut h);
    h.closed("sp-a", "t1");
    h.bead("sp-b", "closed", &[]);
    *h.lc.waiting.borrow_mut() = vec![("sp-a".into(), "t1".into()), ("sp-b".into(), "t2".into())];
    *h.lc.since.borrow_mut() = [("sp-a".to_string(), 100), ("sp-b".to_string(), 500)].into();
    h.run();
    assert!(h.logged("CHECK6 sp-a: spira/sp-a queued for gate-worker at t1"));
    assert_eq!(pushed(&h, &cap, "spira_landing_ungated_since"), [500.0]);

    let mut gated = h_worker(LandMode::Queue);
    let cap = watched(&mut gated);
    gated.closed("sp-a", "t1");
    *gated.lc.waiting.borrow_mut() = vec![("sp-a".into(), "t1".into())];
    *gated.lc.since.borrow_mut() = [("sp-a".to_string(), 100)].into();
    gated.run();
    assert_eq!(pushed(&gated, &cap, "spira_landing_ungated_since"), [0.0]);
}

#[test_id(t03npx8)]
#[test]
fn a_pass_that_cannot_read_the_rows_pushes_the_last_ungated_time_and_not_its_own() {
    let mut h = h_worker(LandMode::Queue);
    let cap = watched(&mut h);
    h.bead("sp-b", "closed", &[]);
    *h.lc.waiting.borrow_mut() = vec![("sp-b".into(), "t2".into())];
    *h.lc.since.borrow_mut() = [("sp-b".to_string(), 500)].into();
    h.run();
    h.clock.t.set(5000);
    *h.lc.down.borrow_mut() = Some("store down".into());
    h.run();
    assert_eq!(
        pushed(&h, &cap, "spira_landing_ungated_since"),
        [500.0, 500.0]
    );
}

#[test_id(txkbwd5)]
#[test]
fn an_item_backed_off_or_with_a_gate_running_is_not_ungated_and_one_whose_back_off_ended_is() {
    let mut h = h_worker(LandMode::Queue);
    let cap = watched(&mut h);
    h.bead("sp-b", "closed", &[]);
    h.bead("sp-c", "closed", &[]);
    h.bead("sp-d", "closed", &[]);
    *h.lc.waiting.borrow_mut() = vec![
        ("sp-b".into(), "t2".into()),
        ("sp-c".into(), "t3".into()),
        ("sp-d".into(), "t4".into()),
    ];
    *h.lc.since.borrow_mut() = [
        ("sp-b".to_string(), 100),
        ("sp-c".to_string(), 200),
        ("sp-d".to_string(), 300),
    ]
    .into();
    let files = Files::new(&h.s.run);
    files.back_off("spira/sp-b", "t2", 2000);
    let q = crate::gateq::GateQueue::new(&h.s.run);
    q.enqueue(&crate::gateq::Job::new(
        "spira",
        "spira/sp-c",
        "sp-c",
        "t3",
        false,
    ))
    .unwrap();
    q.claim(0).unwrap();
    h.run();
    assert_eq!(pushed(&h, &cap, "spira_landing_ungated_since"), [300.0]);

    h.clock.t.set(2500);
    h.run();
    let all = pushed(&h, &cap, "spira_landing_ungated_since");
    assert_eq!(all.last(), Some(&100.0), "{all:?}");
}

#[test_id(tzuyo3y)]
#[test]
fn an_item_the_pass_landed_is_not_the_oldest_ungated_item() {
    let mut h = H::new(LandMode::Push);
    let cap = watched(&mut h);
    h.git.tree.set(true);
    h.closed("sp-d", "t0");
    *h.lc.waiting.borrow_mut() = vec![("sp-d".into(), "t0".into())];
    *h.lc.since.borrow_mut() = [("sp-d".to_string(), 100)].into();
    h.run();
    assert!(
        h.mailbox().contains("landed spira/sp-d\n"),
        "{:?}",
        h.out.lines()
    );
    assert_eq!(pushed(&h, &cap, "spira_landing_ungated_since"), [0.0]);
}
