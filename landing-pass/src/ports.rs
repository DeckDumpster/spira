//! The pass's boundaries, as traits: the bead store (read only), git, the lib.sh seam, the
//! harness programs it runs, process liveness, and the clock. Production implementations are
//! in `real`; the unit tests use recording fakes (`tests`).

use crate::model::{BeadRow, Rebase, Recut};
use std::collections::HashSet;
use std::path::Path;

/// The bead store, read only. Writes go through [`Lib`].
pub trait Beads {
    /// `bd show <ids…> --json`, every row that came back, each joined to its lifecycle
    /// row's state (the read-only view design §3.4 names). Err when the store or the
    /// lifecycle machine could not be read at all — never an empty Ok.
    fn show(&self, ids: &[String]) -> Result<Vec<BeadRow>, String>;
    /// The bead's lifecycle state (spira-lc), re-read live: `-` when the machine holds no
    /// row or cannot be read. [`crate::model::handed_on`] says whether it may land.
    fn bead_lc_state(&self, id: &str) -> String;
    /// The bead's delivery is in a live round (`spira-lc show`: delivery state BATCHED): the
    /// round, not a per-bead gate, judges it. False when it cannot be told.
    fn in_round(&self, id: &str) -> bool;
    /// lib.sh `bead_context <id>` (sp-31hjr): a human-readable block for a mail body.
    /// `now` is a unix epoch second.
    fn context(&self, id: &str, now: i64) -> String;
}

/// `RealGit` answers `spira_refs`, `branch_exists` and `rev_parse` from the ref files, starting
/// git only when they cannot tell, and `tree_on_landing` from the ref files alone.
pub trait Git {
    /// `for-each-ref refs/heads/spira/*` → (short name, tip).
    fn spira_refs(&self, repo: &Path) -> Vec<(String, String)>;
    /// Short names of the `refs/heads/spira/*` branches merged into `base`: one `for-each-ref --merged`.
    fn merged_spira_refs(&self, repo: &Path, base: &str) -> HashSet<String>;
    /// `show-ref --verify refs/heads/<branch>`.
    fn branch_exists(&self, repo: &Path, branch: &str) -> bool;
    fn rev_parse(&self, repo: &Path, rev: &str) -> Option<String>;
    fn is_ancestor(&self, repo: &Path, a: &str, b: &str) -> bool;
    /// Whether merging `tip` into `base` conflicts. `true` where it cannot be told.
    fn conflicts(&self, _repo: &Path, _base: &str, _tip: &str) -> bool {
        true
    }
    /// lib.sh `content_on_base`: the base already holds every change on the branch.
    fn content_on_base(&self, repo: &Path, branch: &str, base: &str) -> bool;
    /// `rev-list --count <range>`; None when it cannot be taken.
    fn count(&self, repo: &Path, range: &str) -> Option<u64>;
    fn fetch(&self, repo: &Path, remote: &str);
    /// How many questions so far git never answered. A "no" given while this grew is a
    /// failure, not an answer, and is not remembered.
    fn unanswered(&self) -> u64 {
        0
    }
    /// A private landing worktree (push mode): exists?
    fn tree_ok(&self, tree: &Path) -> bool;
    fn tree_add_detached(&self, repo: &Path, tree: &Path, at: &str);
    /// The landing tree has `landing` checked out at `base`. False when it cannot be told.
    fn tree_on_landing(&self, _tree: &Path, _base: &str) -> bool {
        false
    }
    /// `checkout -q -B landing <base>` in the landing tree.
    fn tree_checkout_landing(&self, tree: &Path, base: &str) -> bool;
    /// `merge --no-edit -q -m <subject> <branch>`; Err(conflicted paths) after aborting.
    fn tree_merge(
        &self,
        tree: &Path,
        subject: &str,
        branch: &str,
        name: &str,
        email: &str,
    ) -> Result<(), String>;
    fn tree_head(&self, tree: &Path) -> Option<String>;
    fn tree_reset_hard(&self, tree: &Path, to: &str);
    fn tree_merge_abort(&self, tree: &Path);
    /// `git branch -D` with SPIRA_REF_SANCTIONED=1 (halt's orphaned batch branches).
    fn delete_branch(&self, repo: &Path, branch: &str) -> bool;
    /// short names of refs matching a pattern (`for-each-ref --format=%(refname:short)`).
    fn refs_matching(&self, repo: &Path, pattern: &str) -> Vec<String>;
    /// `git log --format=%H%x09%s --grep=<grep> -F <refs…>` (family R, sp-81t4d — `landed`/
    /// `landed_sha`'s one search): "sha\tsubject" per candidate commit, newest first. `refs`
    /// empty or unresolvable is the caller's own "cannot tell" (law-closed-is-not-landed);
    /// this never guesses a ref on its own.
    fn log_grep(&self, repo: &Path, grep: &str, refs: &[String]) -> Option<String>;
    /// `git merge-base <a> <b>`; None when there is no common ancestor (or git fails).
    fn merge_base(&self, repo: &Path, a: &str, b: &str) -> Option<String>;
    /// The tree of `tip` merged onto `base` in memory; None when they do not merge cleanly.
    fn merged_tree(&self, repo: &Path, base: &str, tip: &str) -> Option<String>;
    /// `git diff --name-only <from> <to>`; None when git cannot tell.
    fn changed_paths(&self, repo: &Path, from: &str, to: &str) -> Option<Vec<String>>;
    /// `git log --format=%s <range> [-- <paths…>]`.
    fn log_subjects(&self, repo: &Path, range: &str, paths: &[&str]) -> Option<String>;
    /// `git log -1 --format=%B <sha>^{commit}` — the full commit message body.
    fn commit_body(&self, repo: &Path, sha: &str) -> Option<String>;
    /// `path` in `rev`'s tree; `Ok(None)` when the tree holds none, `Err` when git cannot say.
    fn read_at(&self, repo: &Path, rev: &str, path: &str) -> Result<Option<String>, String>;
}

/// The lib.sh seam (DESIGN.md §6). Every call is one fixed script; every value on stdin.
pub trait Lib {
    /// The gate-owned paths registered for `repo`; Err when the registration cannot be read.
    fn gate_owned(&self, repo: &str) -> Result<Vec<String>, String>;
    fn reopen(&self, id: &str, cause: &str, note: &str);
    fn event(&self, kind: &str, id: &str, title: &str, detail: &str);
    fn noverdict(&self, id: &str, branch: &str, repo: &str, reason: &str, outcome: &str, out: &str);
    /// The gate-unjudged incident, filed in-process through the intake; Ok(the bead id).
    fn file_incident(&self, f: &crate::model::IncidentFiling) -> Result<String, String>;
    /// Closes a filed incident with `evidence` through the lifecycle machine.
    fn close_incident(&self, id: &str, evidence: &str) -> Result<(), String>;
    /// Calls a mender to judge the dead gate the case at `case_path` records; Ok(the bead that calls it).
    fn start_death_diagnosis(
        &self,
        case: &spira_config::gate_death::Case,
        case_path: &Path,
    ) -> Result<String, String>;
    fn ask_rebase_loop(&self, args: &[&str]);
    fn ask_red_recurring(&self, id: &str, branch: &str, repo: &str, class: &str, first_at: &str);
    fn ask_rebase_refused(&self, id: &str, branch: &str, repo: &str, reason: &str);
    fn ask_budget_deferred(&self, branch: &str, repo: &str, n: u32);
    /// Asks the operator whether to retire the test code reviewer; `subject` names the ask, `body` carries each wrong send-back.
    fn ask_retire_reviewer(
        &self,
        _bead: &str,
        _subject: &str,
        _default: &str,
        _body: &str,
    ) -> Result<(), String> {
        Err("this pass cannot raise the ask".into())
    }
    /// Sets `test_review_armed` off.
    fn disarm_reviewer(&self) -> Result<(), String> {
        Err("this pass cannot set the key".into())
    }
    /// Files the test code reviewer's removal as its own item, citing the operator's answer to the ask `subject`; Ok(its id).
    fn file_reviewer_removal(&self, _subject: &str) -> Result<String, String> {
        Err("this pass cannot file the removal".into())
    }
    fn ask_repo_unreadable(&self, repo: &str, path: &Path);
    fn rebase(&self, branch: &str, onto: &str, repo: &Path, name: &str) -> Rebase;
    fn recut(&self, branch: &str, onto: &str, repo: &Path, name: &str) -> Recut;
    fn bump_requeue(&self, id: &str, reason: &str);
    fn requeues_of(&self, id: &str) -> u32;
    fn conflict_note(&self, args: &[&str]) -> String;
    fn other_beads(&self, repo: &Path, branch: &str, base: &str, files: &str) -> String;
    fn pr_merged(&self, repo: &Path, branch: &str) -> bool;
    fn note(&self, id: &str, text: &str);
    /// spira_git_push; Err(its stderr).
    fn push(&self, tree: &Path, remote: &str, refspec: &str) -> Result<(), String>;
    fn land_subject(&self, id: &str) -> String;
    fn deliver_delivered(&self, id: &str, sha: &str);
    fn close_on_land(&self, id: &str, sha: &str);
    /// `spira-lc content-on-base <id> <proof> landing-pass`: the bead's work is already on the
    /// base. True when the store recorded it; a refusal is logged with its exit and stderr.
    fn content_on_base(&self, id: &str, proof: &str) -> bool;
    /// hel's `reap-landed-branch` chokepoint; `Err` is why the branch was left.
    fn reap_landed(&self, id: &str, branch: &str, repo: &Path, why: &str) -> Result<(), String>;
    fn prune_worktrees(&self, repo: &Path);
    /// `spira_ask_refresh_loop <repo> <name> <branch> <id> <base_fq> <n>` — needs_refresh's
    /// escalation when a pull request has been refreshed `SPIRA_PR_REFRESH_MAX` times.
    fn ask_refresh_loop(
        &self,
        repo: &Path,
        name: &str,
        branch: &str,
        id: &str,
        base_fq: &str,
        n: u32,
    );
    /// A merged pull request: the bead event `ContentOnBase`, when the change is in force on the base.
    /// True when it was recorded; false when it was not, which is logged.
    fn deliver_pr_merged(&self, repo: &Path, id: &str, branch: &str, merge_sha: &str) -> bool;
    /// `spira_git_push --force-with-lease -u <remote> <branch>`; Err(its stderr).
    fn force_push(&self, repo: &Path, remote: &str, branch: &str) -> Result<(), String>;
}

/// A pull request's red required check: the head it was red at, the failing job and the
/// failing lines of its log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrRed {
    pub head: String,
    pub jobs: Vec<String>,
    pub fail_lines: Vec<String>,
}

/// What `round-vm image-check` says about the testenv image a tip needs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ImageCheck {
    #[default]
    Present,
    Absent(String),
    /// The repository's round executor, not this host, lacks the image.
    ExecutorAbsent {
        tag: String,
        executor: String,
    },
    Unreadable(String),
}

/// The harness programs the pass runs as subprocesses (DESIGN.md §2.5).
pub trait Tools {
    /// Starts the test code reviewer's session for `bead`'s tip beside the gate run, when it is due.
    fn review_start(&self, _repo: &str, _bead: &str, _tip: &str) {}
    /// The review of `bead` at `tip`; None when it has none.
    fn review_look(&self, _bead: &str, _tip: &str) -> Option<gate::test_review::record::Record> {
        None
    }
    /// The review once it ends or `until` (unix seconds) passes, whichever is first.
    fn review_wait(
        &self,
        bead: &str,
        tip: &str,
        _until: u64,
    ) -> Option<gate::test_review::record::Record> {
        self.review_look(bead, tip)
    }
    /// Keeps that the gate passed `tip` while its review's send-backs stood.
    fn review_gate_passed(&self, _bead: &str, _tip: &str) {}
    /// The gate judge's ruling on one refutation of a send-back; Err is no ruling.
    fn judge_refutation(
        &self,
        _ask: &gate::ports::RefuteAsk,
    ) -> Result<gate::ports::Refuted, String> {
        Err("no judge".into())
    }
    /// Keeps `rec` as the review of its tip.
    fn review_keep(&self, _rec: &gate::test_review::record::Record) {}
    /// Counts one send-back the gate judge found wrong (`test_review_wrong_sendbacks`).
    fn wrong_send_back_counted(&self) {}
    /// Ends a running review with no verdict, recording who ended it.
    fn review_end(&self, _bead: &str, _tip: &str, _by: gate::test_review::record::EndedBy) {}
    /// The test registry's deny list in force now, as `test-registry deny-list` prints it.
    fn deny_list(&self) -> Result<String, String>;
    /// The host's pressure readings now: one `cpu|memory|io <psi line>` per line.
    fn pressure(&self) -> String;
    /// `round-vm image-check --repo <repo> --tree <tree> --rev <rev>`: does the place `repo`'s rounds run hold the testenv image `rev` needs.
    fn image_check(&self, repo: &str, tree: &Path, rev: &str) -> ImageCheck;
    /// `testenv lint <tip> <repo>` → (status, output): 0 passed (or on record), 1 red, else
    /// the check could not run.
    fn lint(&self, tip: &str, repo: &Path) -> (i32, String);
    /// gate.sh <branch> <repo> with SPIRA_GATE_LOCK_WAIT / SPIRA_GATE_BEAD → (status, transcript).
    fn gate(&self, branch: &str, repo: &str, lock_wait: &str, bead: &str) -> (i32, String);
    /// Start gate.sh exactly as [`Tools::gate`] runs it, without waiting (DESIGN.md §8 D14).
    /// Returns a ticket that [`Tools::gate_wait_any`] hands back with the gate's result.
    fn gate_start(&self, branch: &str, repo: &str, lock_wait: &str, bead: &str) -> u64;
    /// Block until any started gate finishes → (ticket, status, transcript); None when none
    /// is running.
    fn gate_wait_any(&self) -> Option<(u64, i32, String)>;
    /// Free slots in gate.sh's host-wide admission pool of `par` slots, probed now; None
    /// when it cannot be told.
    fn gate_slots_free(&self, par: usize) -> Option<usize>;
    /// `gate cancel <bead> --why <why>`: ask the bead's running gate to stop → (status, output).
    fn gate_cancel(&self, bead: &str, why: &str) -> (i32, String);
    /// confine.sh <id> <branch> <repo-path> <base> <labels> → (status, output).
    fn confine(
        &self,
        id: &str,
        branch: &str,
        repo: &Path,
        base: &str,
        labels: &str,
    ) -> (i32, String);
    /// `skew refresh <repo> [flags…]` → its output.
    fn skew_refresh(&self, repo: &Path, flags: &[&str]) -> String;
    /// An ensure program, by bare name (`unit-ensure`, `target-reap`), or a script path
    /// (systemd/ is not on PATH), when executable → its lines.
    fn ensure(&self, script: &Path) -> Vec<String>;
    /// `rebase-stale <id> <repo>` for a branch the gate found no longer merges (gate
    /// NO_VERDICT reason=conflict, gate/DESIGN.md) → its exit: 0 rebased and certified, 1
    /// reopened on a real conflict, 2 reopened on a red gate, 3 not attempted.
    fn rebase_stale(&self, id: &str, repo: &str) -> i32;

    // ── forge (sp-t4y60): land_pr's GitHub calls, the pr pass's own seam onto the forge ──

    /// `forge pr-state <repo> <selector>` → `open`/`merged`/`closed`/`unknown`; None only
    /// when the program itself could not be run (never a guess at the word).
    fn forge_pr_state(&self, repo: &Path, selector: &str) -> Option<String>;
    /// `forge pr-create <repo> <head> <base> <title>` (body on stdin) → the new PR number,
    /// or what the forge said on stderr.
    fn forge_pr_create(
        &self,
        repo: &Path,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<u64, String>;
    /// `forge pr-list-open <repo>` → `(number, headRefName)` per open PR.
    fn forge_pr_list_open(&self, repo: &Path) -> Vec<(u64, String)>;
    /// `forge pr-mergeability <repo> <selector>` → `DIRTY`/`CLEAN`/`UNKNOWN`; None only when
    /// the program could not be run.
    fn forge_pr_mergeability(&self, repo: &Path, selector: &str) -> Option<String>;
    /// `forge pr-red <repo> <selector>` → the PR's red required check, or None when it is
    /// not red or cannot be read.
    fn forge_pr_red(&self, repo: &Path, selector: &str) -> Option<PrRed>;
    /// `forge pr-automerge <repo> <selector>`: `Ok` armed; `Err` what the forge printed, which is
    /// its `unprotected:` line when the base requires no status check and may be empty otherwise.
    fn forge_pr_automerge(&self, repo: &Path, selector: &str) -> Result<(), String>;
}

pub trait Procs {
    /// lib.sh `holder_alive`: a live hold pidfile, or a live dwarf pidfile whose process is
    /// the dwarf binary (or the retired dwarf.sh).
    fn holder_alive(&self, id: &str) -> bool;
}

pub trait Clock {
    fn now(&self) -> u64;
    fn sleep(&self, secs: u64);
}

impl PrRed {
    /// Parse `forge pr-red` output; empty output is not red.
    pub fn parse(out: &str) -> Option<PrRed> {
        let mut red = PrRed {
            head: String::new(),
            jobs: Vec::new(),
            fail_lines: Vec::new(),
        };
        for l in out.lines() {
            if let Some(h) = l.strip_prefix("head ") {
                red.head = h.trim().to_string();
            } else if let Some(j) = l.strip_prefix("job ") {
                red.jobs.push(j.trim().to_string());
            } else if let Some(f) = l.strip_prefix("fail-line: ") {
                red.fail_lines.push(f.to_string());
            }
        }
        (!red.head.is_empty() && !red.jobs.is_empty()).then_some(red)
    }
}
