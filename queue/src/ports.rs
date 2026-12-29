//! Every effect queue has on the world, as a trait (DESIGN.md §6): git, bd reads, the
//! lib.sh seam, the harness scripts, the forge, spira-lc, the config, the clock, the
//! environment and the two output streams. `real.rs` implements them against the host;
//! the unit tests implement them as fakes.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::batches::{self, BatchRecord, Door};
use crate::model::{BeadRow, LandMode, LcBeadRow, RangeCommit};
use crate::records::Kv;
use spira_config::fact_kind::FactKind;

const NO_STORE: &str = "the batch machine is not on the control store";

/// Settings as conf.sh resolves them (seam R1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The harness script directory (`$SPIRA_HOME`, where lib.sh lives).
    pub home: PathBuf,
    pub run: PathBuf,
    pub queue_dir: PathBuf,
    pub releases: Option<PathBuf>,
    pub forge: PathBuf,
    pub repo_map: Option<PathBuf>,
    /// The batcher program: `batcher` by name on the launcher's PATH (sp-gypjk); a field only
    /// so a unit test can hand in a stub (None: no batcher program at all).
    pub batcher_bin: Option<PathBuf>,
    /// `SPIRA_BATCHER_ENABLE=0`: the operator cuts rounds by hand, so queue cuts none (the
    /// switch that replaced `batcher_bin = "/bin/true"`).
    pub batcher_off: bool,
    /// The spira-lc program: `spira-lc` by name on the launcher's PATH.
    pub lc_bin: Option<PathBuf>,
    pub submitted_label: String,
    pub home_repo: String,
    /// `$SPIRA_DB`.
    pub db: String,
    pub transition_pollsec: u64,
    pub transition_maxsec: u64,
    pub preflight_wall_secs: u64,
    /// The verdict pass's thresholds, as conf.sh resolved them (DESIGN-verdict.md §3).
    pub verdict: VerdictSettings,
    /// `SPIRA_GIT_NAME` / `SPIRA_GIT_EMAIL` (declared values): the identity a batch merge
    /// commits as.
    pub git_name: String,
    pub git_email: String,
    /// `SPIRA_MAIL_SESSION_MAILBOX` (declared value): the mailbox `notify`/`divergence`
    /// alarm into.
    pub mailbox: String,
    /// `SPIRA_ROUND_CERTIFY_WALL_SECS` (declared value): the wall `round certify` allows the
    /// round VM's corpus.
    pub round_wall_secs: u64,
    /// `SPIRA_PREFLIGHT_TIMEOUT` (declared value): what the round's image preflight fence is
    /// allowed, which the hang guard on a pass adds to the suites' cap.
    pub preflight_limit_secs: u64,
    /// `SPIRA_RESULTS_KEEP_DAYS` / `SPIRA_RESULTS_PRUNE_MAX` (declared values): how a round's
    /// results write prunes `<run>/rounds`.
    pub results_retention: spira_config::results_retention::Retention,
    /// `SPIRA_QUEUE_ROUNDS_MAX` (declared value): how many rounds may be open at once per repo.
    pub rounds_max: usize,
    /// `SPIRA_QUEUE_TEXT_ONLY` (declared value, split): the paths a bead may touch and land by
    /// lint alone.
    pub text_only: Vec<String>,
    /// `SPIRA_PUBLISH_RED_PRIORITY` (declared value): the priority of a red publish's tracker.
    pub publish_red_priority: String,
    /// `SPIRA_PUBLISH_RED_ESCALATE_AFTER` (declared value): consecutive red publish PRs of one
    /// repo after which the operator is mailed once.
    pub publish_red_escalate_after: usize,
    /// `SPIRA_PUBLISH_SETTLE_DEFER_MAX` (declared value): consecutive ticks a publish rerun or
    /// supersede may defer to a local round pass before it runs anyway. `None` when the key
    /// does not resolve, so only the settle that needs it refuses; a round verb must stay able
    /// to abandon a round under a registry that lacks it.
    pub publish_defer_max: Option<usize>,
    /// `SPIRA_PUBLISH_NO_RUN_SECS` (declared value): seconds a publish PR's branch may go
    /// without a gate run. `None` when the key does not resolve; only a no-run settle refuses.
    pub publish_no_run_secs: Option<u64>,
    /// `SPIRA_HOME_REPO_SHIPS_RELEASE`: `None` when the key does not resolve; a landing of the Home repository then refuses.
    pub home_ships_release: Option<bool>,
    /// `SPIRA_GATE_TIMEOUT`: `None` when the key does not resolve; a gate-running verb then refuses.
    pub gate_timeout: Option<u64>,
    /// `SPIRA_GATE_LOCK_WAIT` as configured; it may only raise the wait handed to gate.sh.
    pub gate_lock_wait: Option<String>,
}

/// `SPIRA_QUEUE_CI_MAXSEC[_<NAME>]`, `SPIRA_QUEUE_CI_IDLE_SEC[_<NAME>]` (already resolved for
/// the named repository), `SPIRA_QUEUE_INFRA_RETRIES`, `SPIRA_QUEUE_LOCK_WAIT`,
/// `SPIRA_QUEUE_LOCK_STARVE_MAX`, `SPIRA_INCIDENT_PRIORITY`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerdictSettings {
    pub ci_maxsec: u64,
    pub ci_idle_sec: u64,
    pub infra_retries: u64,
    pub lock_wait: u64,
    pub lock_starve_max: u64,
    pub capacity_backoff_min: u64,
    pub capacity_backoff_max: u64,
    pub incident_priority: String,
    pub red_tracker_label: String,
    pub mender_label: String,
}

impl Default for VerdictSettings {
    fn default() -> Self {
        VerdictSettings {
            ci_maxsec: 3600,
            ci_idle_sec: 600,
            infra_retries: 2,
            lock_wait: 90,
            lock_starve_max: 5,
            capacity_backoff_min: 300,
            capacity_backoff_max: 3600,
            incident_priority: "1".into(),
            red_tracker_label: String::new(),
            mender_label: "mender-failure".into(),
        }
    }
}

/// One repository as lib.sh resolves it (seam R1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoCtx {
    pub name: String,
    /// `repo_root`; None when the map does not carry the name.
    pub path: Option<PathBuf>,
    pub mode: LandMode,
    /// `spira_landref <path>`; None when it cannot be resolved.
    pub landref: Option<String>,
    /// `repo_field <name> land` / `base` — the legacy map's raw columns (agreement check).
    pub map_land: String,
    pub map_base: String,
    /// `spira_publish_forge <name>`: (remote, branch).
    pub publish: Option<(String, String)>,
    /// The repository is declared to publish nowhere (`SPIRA_PUBLISH_REMOTE_<NAME>=none`).
    pub unpublished: bool,
    /// `[publish.<name>] mode`: whether green work goes out as a forge PR or a fast-forward push.
    pub publish_mode: spira_config::PublishMode,
    /// `git remote` of the checkout.
    pub remotes: Vec<String>,
}

impl RepoCtx {
    /// `ref_remote <ref> <repo>`: the prefix before the first `/` when it is a remote here.
    pub fn ref_remote(&self, r: &str) -> Option<String> {
        let (prefix, _) = r.split_once('/')?;
        self.remotes
            .iter()
            .any(|x| x == prefix)
            .then(|| prefix.to_string())
    }

    /// The name to read `r` by: a remote-tracking ref in full, since a local branch of the
    /// same name shadows the short one.
    pub fn read_ref(&self, r: &str) -> String {
        match self.ref_remote(r) {
            Some(remote) => format!("refs/remotes/{remote}/{}", ref_branch(r)),
            None => r.to_string(),
        }
    }
}

/// `ref_branch`: everything after the first `/`.
pub fn ref_branch(r: &str) -> &str {
    r.split_once('/').map_or(r, |(_, b)| b)
}

pub trait Git {
    /// `rev-parse --verify -q <rev>`.
    fn rev_parse(&self, repo: &Path, rev: &str) -> Option<String>;
    fn is_ancestor(&self, repo: &Path, a: &str, b: &str) -> bool;
    /// `merge-base <a> <b>`; None when they share no history.
    fn merge_base(&self, repo: &Path, a: &str, b: &str) -> Option<String>;
    /// The tree of `tip` merged onto `base` in memory; None when they do not merge cleanly.
    fn merged_tree(&self, repo: &Path, base: &str, tip: &str) -> Option<String>;
    /// Merging `tip` onto `base` in memory: None when it merges cleanly, else the conflicting paths.
    fn base_conflict_paths(&self, repo: &Path, base: &str, tip: &str) -> Option<Vec<String>>;
    /// A commit on `onto` that undoes `parent..commit`, made with no worktree: the tree of
    /// `merge-tree --merge-base=<commit> <onto> <parent>`, committed as `git_name <git_email>`
    /// with `message`. Err is the conflicting paths (empty when git cannot say).
    #[allow(clippy::too_many_arguments)]
    fn revert_onto(
        &self,
        repo: &Path,
        onto: &str,
        commit: &str,
        parent: &str,
        message: &str,
        git_name: &str,
        git_email: &str,
    ) -> Result<String, Vec<String>>;
    /// `update-ref <ref> <new> [<old>]` — a CAS when `old` is given.
    fn update_ref(&self, repo: &Path, refname: &str, new: &str, old: Option<&str>) -> bool;
    /// `show-ref --verify --quiet <ref>`.
    fn ref_exists(&self, repo: &Path, refname: &str) -> bool;
    /// `symbolic-ref -q --short HEAD`.
    fn current_branch(&self, repo: &Path) -> Option<String>;
    fn fetch(&self, repo: &Path, remote: &str, branch: &str) -> Result<(), String>;
    /// The tip of `branch` as the remote itself reports it (`ls-remote`); `None` when it has none.
    fn remote_tip(&self, repo: &Path, remote: &str, branch: &str)
        -> Result<Option<String>, String>;
    /// `log -z --format=%H%x1f%P%x1f%s <range>`, newest first.
    fn log_range(&self, repo: &Path, range: &str) -> Result<Vec<RangeCommit>, String>;
    /// `cat-file -e <sha>^{commit}`.
    fn commit_exists(&self, repo: &Path, sha: &str) -> bool;
    /// `diff --numstat a b`: (path, added, deleted) per file; binary files count 0/0.
    fn numstat(&self, repo: &Path, a: &str, b: &str) -> Result<Vec<(String, u32, u32)>, String>;
    /// Whether `path` exists in the tree at `rev`.
    fn path_exists(&self, repo: &Path, rev: &str, path: &str) -> bool;
    /// `path` as it is in the tree at `rev`; None when absent.
    fn file_at(&self, repo: &Path, rev: &str, path: &str) -> Option<String>;
    /// [`Git::file_at`] that keeps `Ok(None)` for a path the tree lacks; Err when git cannot say.
    fn read_at(&self, repo: &Path, rev: &str, path: &str) -> Result<Option<String>, String>;
    /// [`Git::is_ancestor`] that is Err, not false, when git cannot say.
    fn ancestry(&self, repo: &Path, a: &str, b: &str) -> Result<bool, String>;
    /// [`Git::merge_base`] that says why there is none.
    fn fork_point(&self, repo: &Path, a: &str, b: &str) -> Result<String, String>;
    /// `grep -l -F <needle>` at `rev`, limited to the files matching the glob pathspec.
    /// Err when git cannot say; a caller for which that is no match says so.
    fn grep_files(
        &self,
        repo: &Path,
        rev: &str,
        needle: &str,
        glob: &str,
    ) -> Result<Vec<String>, String>;
    /// `branch [-f] <name> <sha>`.
    fn branch_set(&self, repo: &Path, name: &str, sha: &str, force: bool) -> bool;
    /// `branch -D <name>`.
    fn branch_delete(&self, repo: &Path, name: &str) -> bool;
    /// `branch -D <name>` with `SPIRA_REF_SANCTIONED=1` — the ref guard's consent for a
    /// `spira/*` deletion (the verdict's own batch branch and stale queue refs).
    fn branch_delete_sanctioned(&self, repo: &Path, name: &str) -> bool;
    /// `for-each-ref --format='%(refname:short) %(objectname)' <prefix>*`.
    fn branches(&self, repo: &Path, prefix: &str) -> Vec<(String, String)>;
    fn worktree_prune(&self, repo: &Path);
    /// `Err` is git's own words.
    fn worktree_add_detached(&self, repo: &Path, path: &Path, sha: &str) -> Result<(), String>;
    fn worktree_remove(&self, repo: &Path, path: &Path);
    /// Puts `wt` at `sha` in place (`reset --hard` + `clean -fd`), adding it only when it has
    /// no `.git`; `Err` is git's own stderr, last lines.
    fn worktree_reset(&self, repo: &Path, wt: &Path, sha: &str) -> Result<(), String>;
    /// `merge --no-edit --no-ff -F <msgfile> <tip>` as `git_name <git_email>`; false on
    /// conflict.
    fn merge_no_ff(
        &self,
        wt: &Path,
        message: &str,
        tip: &str,
        git_name: &str,
        git_email: &str,
    ) -> bool;
    fn merge_abort(&self, wt: &Path);
    /// Replays `upstream..tip` onto `onto` in a throwaway worktree at `scratch`, leaving every
    /// branch alone: Ok(the rebased tip), or Err(the conflicting paths; empty when the rebase
    /// could not be attempted).
    #[allow(clippy::too_many_arguments)]
    fn rebase_onto(
        &self,
        repo: &Path,
        scratch: &Path,
        tip: &str,
        upstream: &str,
        onto: &str,
        git_name: &str,
        git_email: &str,
    ) -> Result<String, Vec<String>>;
    /// Merges `onto` into `tip` in a throwaway worktree at `scratch`, resolving the conflict by
    /// the mechanical rules; no branch moves.
    #[allow(clippy::too_many_arguments)]
    fn resolve_into(
        &self,
        repo: &Path,
        scratch: &Path,
        job: &ResolveJob,
        git_name: &str,
        git_email: &str,
    ) -> rebase_stale::merge_into::Outcome;
    /// Moves `refs/heads/spira/<id>` from `from` to `to` by compare-and-swap, once no live,
    /// dirty or foreign worktree holds it. A worktree holding only `old_tip` (empty: none
    /// recorded) is reset to `to`, the tip kept at `refs/spira/superseded/<id>`.
    #[allow(clippy::too_many_arguments)]
    fn move_branch(
        &self,
        repo: &Path,
        run: &Path,
        id: &str,
        from: &str,
        to: &str,
        old_tip: &str,
        status: &dyn Fn(&str) -> rebase_stale::seam::BeadStatus,
    ) -> Result<(), String>;
    /// Deletes `refs/spira/superseded/<id>` of every item whose row is terminal; the ids deleted.
    fn prune_superseded(
        &self,
        repo: &Path,
        status: &dyn Fn(&str) -> rebase_stale::seam::BeadStatus,
    ) -> Vec<String>;
    /// `status --porcelain` is empty.
    fn is_clean(&self, wt: &Path) -> bool;
}

/// What one resolution merges into what.
pub struct ResolveJob {
    pub id: String,
    pub certified_tip: String,
    pub onto: String,
    pub onto_label: String,
    pub batch: String,
}

pub trait Bd {
    /// `bd show <ids…> --json`, chunked. Err when bd fails or answers non-JSON.
    fn show(&self, ids: &[String]) -> Result<Vec<BeadRow>, String>;
}

/// Why the content door filed or noted nothing, in the door's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotFiled {
    /// The door judged the write and refused it: sending it again changes nothing.
    Refused(String),
    /// No answer to act on: the write may have committed.
    Unknown(String),
}

/// The lib.sh seam (DESIGN.md §6). Every value travels on the child's stdin.
pub trait Lib {
    /// R1: settings and, when `repo` is Some (or the home repo), that repository.
    fn context(&self, repo: Option<&str>) -> Result<(Settings, RepoCtx), String>;
    /// R22: `spira_repos` — the home repository first, then every other registered name.
    /// Err when the seam fails or answers nothing.
    fn repos(&self) -> Result<Vec<String>, String>;
    /// The repo registry as its map has it: unlike [`Lib::repos`], it adds no home repository.
    fn registry(&self) -> spira_config::repos::Registry;
    /// `spira_toml_resolve` (only the transitions ask).
    fn toml_path(&self) -> Option<PathBuf>;
    /// R20: `repo_land` and `spira_landref` read back after a transition's write.
    fn readback(&self, name: &str) -> (String, String);
    fn bead_reopen(&self, id: &str, cause: &str, suites: &str) -> bool;
    fn cause_event(&self, id: &str, cause: &str);
    fn release_claim(&self, id: &str);
    /// `bdq close <id> --reason-file -`, the reason on stdin. `true` only on a clean exit.
    fn bead_close(&self, id: &str, reason: &str) -> bool;
    /// A plain close (not `--landing`) of a bead that is not in delivery; Err carries the refusal.
    fn bead_retire(&self, id: &str, reason: &str) -> Result<(), String>;
    /// `hel reap-landed-branch <id> <branch> <root> <why>` for the repository the
    /// `repo:` label names. Ok(false): that repository or branch is not here, nothing to
    /// reap; Err: the Hel refused or failed (it remains the backstop).
    fn reap_landed_branch(
        &self,
        id: &str,
        repo: &str,
        branch: &str,
        why: &str,
    ) -> Result<bool, String>;
    fn gh_issue_closeout(&self, id: &str, sha: &str, repo: &Path);
    fn comment(&self, id: &str, text: &str);
    /// `mailbox`: `Settings::mailbox` (`SPIRA_MAIL_SESSION_MAILBOX`'s declared value).
    /// False when nothing was delivered.
    fn notify(&self, mailbox: &str, repo: &str, subject: &str, body: &str) -> bool;
    fn event(&self, kind: &str, title: &str, detail: &str);
    /// R11: is forge an ancestor of local (alarms once per foreign tip if not). `mailbox`:
    /// `Settings::mailbox`.
    fn divergence(
        &self,
        mailbox: &str,
        queue_dir: &Path,
        repo: &str,
        path: &Path,
        forge: &str,
        local: &str,
    ) -> Divergence;
    /// R12: `spira_git_push <path> -q <remote> <refspec>`.
    fn push(&self, path: &Path, remote: &str, refspec: &str) -> bool;
    /// `refspec` pushed so that it takes effect only if `branch` is at `expect` at the remote.
    fn push_leased(
        &self,
        path: &Path,
        remote: &str,
        refspec: &str,
        branch: &str,
        expect: &str,
    ) -> Result<(), String>;
    /// R13: Ok, or Err(REBASE_FAILURE).
    fn rebase(&self, branch: &str, onto: &str, path: &Path, name: &str) -> Result<(), String>;
    fn land_subject(&self, id: &str) -> String;
    /// R15: `queue_sort_rows` over `<id> <tip> <epoch>` rows; returns `<id> <tip>` rows.
    /// `express`: the beads whose lifecycle row carries Express.
    fn sort_rows(
        &self,
        express: &HashSet<String>,
        prio_json: &str,
        rows: &str,
    ) -> Vec<(String, String)>;
    fn cancel_runs(&self, forge: &Path, path: &Path, branch: &str);
    fn format_batch(&self, wt: &Path, base: &str, name: &str);
    /// `_pf_gate` under a wall of `wall_secs`: (rc, output); 124 = wall hit.
    fn pf_gate(&self, branch: &str, name: &str, stamp: &str, wall_secs: u64) -> (i32, String);
    /// R23: `content create <title> --type bug`, `actor` on the body's first line → the new
    /// id, or why there is none (logged too).
    fn create_bug(
        &self,
        actor: &str,
        title: &str,
        priority: &str,
        labels: &str,
        body: &str,
    ) -> Result<String, NotFiled>;
    /// Records on bead `id`, not yet claimable, the item `origin` it was filed from.
    fn record_origin(&self, actor: &str, id: &str, origin: &str) -> Result<(), NotFiled>;
    /// The fix bead of a test that flipped (`gate::flip::file_bead`) → its id.
    fn file_flip_fix(
        &self,
        run: &Path,
        repo: &str,
        title: &str,
        body: &str,
        test: &str,
    ) -> Result<String, String>;
    /// The records that say whether a flipped test already has an open fix item.
    fn fix_records(&self) -> Box<dyn gate::flip::FixRecords + '_>;
    /// Append `note` to bead `id` when it is still open: `Ok(false)` when it is closed or
    /// unknown, `Err` when the note did not land — either way the caller then files a new bead.
    fn amend_bug(&self, actor: &str, id: &str, note: &str) -> Result<bool, NotFiled>;
    /// True when bead `id` has a lifecycle row that is not terminal (a fix in flight).
    fn bead_live(&self, id: &str) -> bool;
}

/// The harness scripts and binaries queue runs as whole programs.
pub trait Scripts {
    /// `testenv lint [--verify] <tip> <repo path>`: the repository's declared compile-and-lint
    /// check at that exact tip, run and recorded (or, with `verify`, only read back): (rc, output).
    fn lint(&self, tip: &str, repo: &Path, verify: bool) -> (i32, String);
    /// `testenv --suites <check> <tip> <repo name>`: one named suite in a container at that tip;
    /// a non-empty `tests` adds `--tests <names>`, so only those tests run;
    /// `deny_list` is the snapshot file testenv reads as `SPIRA_TEST_DENY_LIST`.
    fn suite_run(
        &self,
        check: &str,
        tip: &str,
        repo: &str,
        first_check: bool,
        tests: &[String],
        deny_list: &Path,
    ) -> (i32, String);
    /// `gate.sh <branch> <repo>` with SPIRA_GATE_BEAD: (rc, output).
    fn gate(&self, branch: &str, repo: &str, bead: &str, lock_wait: &str) -> (i32, String);
    /// `mail send operator --from "Spira Queue <queue@spira>" --subject S`, body on stdin.
    fn mail_operator(&self, subject: &str, body: &str);
    fn batcher_cut(&self, bin: &Path, repo: &str, wait_zero: bool) -> i32;
    /// `<bin> path-attribute <repo> --members M --reds FILE`: the verdict text, empty when it cannot run.
    fn path_attribution(
        &self,
        bin: &Path,
        repo: &str,
        members: &str,
        base: &str,
        reds: &Path,
    ) -> String;
    /// `<bin> <args…>` — the release producer. `bin` is resolved by the caller
    /// (`deploy::release_bin`, §8 D14): the round's own `<bins>/release` when it exists,
    /// never bare `release` from the launcher's PATH while a bin-dir is in play — the
    /// builder and the build must be the same commit. `SPIRA_DB=<db>` is in its environment
    /// (`release verify`'s pre-activate store check reads it). Stdout and stderr are kept
    /// apart: `release build` answers the sha on stdout.
    fn release(&self, bin: &Path, args: &[String], db: &str) -> RunOut;
    /// The systemd unit this process runs in when the release at `rel` ships it, so activating
    /// `rel` restarts it; `None` outside any unit or in one the release leaves alone.
    fn own_unit_restarted_by(&self, _rel: &Path) -> Option<String> {
        None
    }
    /// [`Scripts::release`] started in a transient unit of its own named for `key`, so a restart
    /// of the caller's unit cannot take it down. Waits for the unit to end; its output is read
    /// back from `log`, stdout and stderr together, and its exit is the exit code. A failing
    /// unit writes `<sha> <why>` to `fault_marker` itself, whether or not this caller survives.
    fn release_detached(
        &self,
        _key: &str,
        bin: &Path,
        args: &[String],
        db: &str,
        _log: &Path,
        _fault_marker: Option<&Path>,
    ) -> Detached {
        Detached::Ended(self.release(bin, args, db))
    }
    /// The declared release's own `release` binary (`$SPIRA_RELEASE/bin/release`), for a step with
    /// no round bin-dir; a refusal naming `SPIRA_RELEASE` when it is not declared.
    fn release_tool(&self) -> Result<PathBuf, String>;
    /// Builds the release artifacts a landing ships into `<wt>/target/release`, in a leased build
    /// directory held until the returned guard is dropped. `who` names the lease's holder.
    fn build_release(
        &self,
        wt: &Path,
        who: &str,
        repo: &str,
    ) -> Result<Box<dyn std::any::Any>, String>;
    /// Stops every live unit and scope the legs of `batch` in `repo` run in and waits for each to
    /// exit: the names it stopped. `Err` when one outlived the wait or the units cannot be read.
    fn stop_round_legs(&self, repo: &str, batch: &str) -> Result<Vec<String>, String>;
    /// Whether any unit or scope the legs of `batch` in `repo` run in is live; true when the
    /// units cannot be read, as a round that may be running is not abandoned.
    fn round_legs_live(&self, repo: &str, batch: &str) -> bool;
    /// Stops those scopes and waits for each to exit, leaving the legs that drive the round.
    fn stop_pass_scopes(&self, repo: &str, batch: &str) -> Result<Vec<String>, String>;
    /// A user unit's `ActiveState` (`systemctl --user show -p ActiveState --value`); `unknown` when unreadable.
    fn unit_active_state(&self, unit: &str) -> String;
    /// `round-vm run <tree> --results-dir <results> --base <base> --round-batch <batch> --round-repo <repo>` under `timeout <wall_secs>`: the full
    /// corpus of `tree` on the round VM. Exit 0/1 ran (the results say which suites are red);
    /// 124/137 hit the wall; anything else is the harness's fault.
    /// `handle` is where the run's pid is written while it runs: the pid
    /// other verbs address. The pid is the `timeout` wrapper, so a TERM reaches round-vm through it.
    /// `deny_list` is the round's snapshot file, handed to round-vm as `--deny-list`.
    /// `host_only` pins the pass to this host (`--place host`): it never runs on a VM.
    /// `only` is `--only <step>`: set up, then run that one step whole and nothing else.
    /// `pass` is `--pass-id`: the identifier of the pass on the repository's round executor, which
    /// the round's record names so a later process can find the pass there.
    /// `lint_batch` is `--lint-batch`: the unlanded batch `tree` is stacked on, whose members the
    /// lint is told beside the round's.
    #[allow(clippy::too_many_arguments)]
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
    ) -> RunOut;
    /// `test-registry deny-list --at <at>`: the registry's deny-list snapshot, the text a round hands to every pass.
    fn deny_list(&self, at: u64) -> Result<String, String>;
    /// `test-registry clear-landed --bead <id>… --actor queue`: the registry rows naming landed beads are over. Returns the cleared test ids.
    fn clear_landed(&self, beads: &[String]) -> Result<Vec<String>, String>;
    /// `round-vm recipe-sha [--tree <dir>]`: the recipe hash of the release, or of the tree; None when unreadable.
    fn recipe_sha(&self, tree: Option<&Path>) -> Option<String>;
    /// `round-vm image-check --repo <repo> --tree <tree> --rev <rev> [--build]`: whether the place `repo`'s rounds run holds the image `rev` needs.
    fn image_check(&self, repo: &str, tree: &Path, rev: &str, build: bool) -> ImageCheck;
    /// `round-vm run <tree> --ci-entry <command> --ci-image <image> --ci-workdir <dir> --results-dir <results> --round-batch <batch> --round-repo <repo>` under `timeout`: a repository
    /// that is not the harness judged by its own full CI entry point on a round VM. Exit 0 GREEN, 1 RED
    /// (`ci.result` in `results`), anything else a fault. `handle` receives the pid and `deny_list` the
    /// round's snapshot exactly as `round_vm`'s do.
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
    ) -> RunOut;
    /// What a pass of `repo` sent to its named round executor is tied to besides the tree: the
    /// round driver's release and build contract, and the controller-owned check policy in force.
    /// None when `repo` names no executor, whose passes keep the places' own handling; an error
    /// when the registration cannot be read, which says nothing about what was registered.
    fn executor_context(&self, repo: &str) -> Result<Option<ExecutorContext>, String>;
    /// `round-vm end-pass --repo <repo> --pass <pass> [--executor <path>] [--ack]`: the executor
    /// the pass was sent to (the registered one when none was recorded) stops the pass
    /// (unless `ack`) and releases what it kept for it; an executor that is unreachable is
    /// asked again when it next answers.
    fn end_executor_pass(
        &self,
        repo: &str,
        pass: &str,
        executor: Option<&str>,
        ack: bool,
    ) -> Result<(), String>;
    /// Runs the registered round checks of a repository with a check policy on a round VM,
    /// each leaving `check.<name>.result` and `check.<name>.out` in `results`.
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
    ) -> RunOut;
    fn pass_alive(&self, pid: u32) -> bool;
    /// `rebase-stale <id> <repo>` for every id, bounded-parallel: (id, result) in input order.
    fn rebase_stale(&self, ids: &[String], repo: &str) -> Vec<(String, RunOut)>;
    /// Start `queue rebase-waiting <repo>` detached, so the landing never waits on it.
    fn rebase_waiting_start(&self, repo: &str) -> bool;
    /// Start `gate prebuild <repo>` in a unit of its own, so neither the landing nor a restart
    /// of the caller waits on or ends the build of the landed `head`.
    fn prebuild_start(&self, repo: &str, head: &str, log: &Path) -> Result<(), String>;
    /// `bash <tree>/spira/boundary.sh sync`: regenerate the wiki page from the landed manifest.
    fn boundary_sync(&self, tree: &Path) -> RunOut;
    /// Whether `<tree>/spira/boundary.sh` exists.
    fn has_boundary_script(&self, tree: &Path) -> bool;
}

/// What a pass on a round executor is tied to besides its tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecutorContext {
    pub driver: String,
    pub policy: String,
    /// The declared `spira.testenv_network`, or why it cannot be read.
    pub network: String,
    /// The declared `spira.testenv_fixture_security`, or why it cannot be read.
    pub fixture_security: String,
    /// The registered `repo.<name>.round_executor` path.
    pub executor: String,
}

/// A finished child: its exit status (127 when it could not run), stdout and stderr.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOut {
    pub rc: i32,
    pub out: String,
    pub err: String,
}

/// How a [`Scripts::release_detached`] wait ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detached {
    Ended(RunOut),
    /// The unit's state could not be read, so how it ended is unknown.
    Unread(String),
}

/// What the forge said to a `workflow-rerun`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rerun {
    Started,
    /// The run is already decided on an unchanged tree; a rerun can only repeat it. Carries the forge's reason.
    Decided(String),
    Failed,
}

/// `pr-automerge`'s answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arm {
    Armed,
    /// No merge call was made: the forge's `unprotected:` line.
    Unprotected(String),
    Failed,
}

pub trait Forge {
    /// `pr-preflight <repo> <head>`: every check `pr-create` would refuse on, before anything is pushed.
    fn pr_preflight(&self, forge: &Path, repo: &Path, head: &str) -> Result<(), String>;
    /// `pr-create <repo> <head> <base> <title>`, body on stdin → the PR number, or the forge's own error.
    fn pr_create(
        &self,
        forge: &Path,
        repo: &Path,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<String, String>;
    fn pr_close(&self, forge: &Path, repo: &Path, pr: &str);
    /// `pr-automerge <repo> <pr> merge`.
    fn pr_automerge(&self, forge: &Path, repo: &Path, pr: &str) -> Arm;
    /// `(pr, head branch)` of every open `spira/queue/*` PR; None when the forge cannot say.
    fn queue_prs(&self, forge: &Path, repo: &Path) -> Option<Vec<(String, String)>>;
    /// Open `spira/publish/*` PRs as `(number, branch)`; None when the forge cannot be listed.
    fn publish_prs(&self, forge: &Path, repo: &Path) -> Option<Vec<(String, String)>>;
    /// One bounded line (DESIGN.md §5).
    fn pr_comment(&self, forge: &Path, repo: &Path, pr: &str, line: &str);
    fn branch_protect(&self, forge: &Path, repo: &Path, branch: &str, checks: &[&str]) -> bool;
    /// `variable-set <repo> <name>`, value on stdin: creates or replaces the repository
    /// variable, or the forge's own error.
    fn variable_set(
        &self,
        forge: &Path,
        repo: &Path,
        name: &str,
        value: &str,
    ) -> Result<(), String>;
    /// `pr-state <repo> <pr>` → `open`, `closed`, `merged` or `unknown`; None when the call failed.
    fn pr_state(&self, forge: &Path, repo: &Path, pr: &str) -> Option<String>;
    /// `check-status <repo> <pr> <branch>` → stdout, or None when the call failed.
    /// `pr-merge-commit`: the sha a merged PR landed as; None when the forge cannot say.
    fn pr_merge_commit(&self, forge: &Path, repo: &Path, pr: &str) -> Option<String>;
    fn check_status(&self, forge: &Path, repo: &Path, pr: &str, branch: &str) -> Option<String>;
    /// `pr-checks <repo> <pr>` → every check on the PR as `(status, conclusion)`, upper-case as
    /// the forge names them; None when the forge cannot say.
    fn pr_checks(&self, forge: &Path, repo: &Path, pr: &str) -> Option<Vec<(String, String)>>;
    /// `run-id <repo> <branch>` → the latest run's id (None when empty or failed).
    fn run_id(&self, forge: &Path, repo: &Path, branch: &str) -> Option<String>;
    /// `run-metadata <repo> <run>` → its stdout (empty when it failed).
    fn run_metadata(&self, forge: &Path, repo: &Path, run: &str) -> String;
    /// `fail-lines <repo> <run> <suites>` → `fail-line: <suite>: <text>` lines (empty when it failed).
    fn fail_lines(&self, forge: &Path, repo: &Path, run: &str, suites: &str) -> String;
    fn run_cancel(&self, forge: &Path, repo: &Path, run: &str);
    /// `dispatch <repo> <ref> <suites>`: whether the forge accepted a new gate run on `ref_`.
    fn workflow_dispatch(&self, forge: &Path, repo: &Path, ref_: &str, suites: &str) -> bool;
    /// `workflow-rerun <repo> <run>`, with `--flip` for the one discriminating rerun of a red test.
    fn workflow_rerun(&self, forge: &Path, repo: &Path, run: &str, flip: bool) -> Rerun;
}

/// What `round-vm image-check` says about the testenv image a tip needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageCheck {
    Present,
    Absent(String),
    /// The repository's round executor, not this host, lacks the image.
    ExecutorAbsent {
        tag: String,
        executor: String,
    },
    Unreadable(String),
}

/// spira-lc (the lifecycle machine's CLI).
pub trait Lc {
    fn available(&self) -> bool;
    /// The control store's rounds, reached through spira-lc's `rc` door; `None` while the batch
    /// machine is not on the store, when the queue's round files are the record.
    fn rounds_door(&self) -> Option<&dyn Door> {
        None
    }
    /// The rounds of `repo` the machine has not ended, oldest first (by creation revision).
    fn open_batches(&self, repo: &str) -> Result<Vec<BatchRecord>, String> {
        batches::open_batches(self.rounds_door().ok_or(NO_STORE)?, repo)
    }
    /// Every round of `repo`, ended or not, oldest first.
    fn batches(&self, repo: &str) -> Result<Vec<BatchRecord>, String> {
        batches::batches(self.rounds_door().ok_or(NO_STORE)?, repo)
    }
    fn batch(&self, repo: &str, id: &str) -> Result<Option<BatchRecord>, String> {
        batches::batch(self.rounds_door().ok_or(NO_STORE)?, repo, id)
    }
    /// Counts `e` in the store's stats record; `Ok(false)` while the machine is not on the store.
    fn record_stat(&self, e: &crate::stats::Event) -> Result<bool, String> {
        match self.rounds_door() {
            Some(d) => crate::stats::record(d, e).map(|()| true),
            None => Ok(false),
        }
    }
    /// The counts of the store's stats record.
    fn stats(&self) -> Result<crate::stats::Stats, String> {
        crate::stats::read(self.rounds_door().ok_or(NO_STORE)?)
    }
    /// The queue's own fields of round `kv` written into its record.
    fn save_batch(&self, repo: &str, kv: &Kv) -> Result<(), String> {
        batches::save(self.rounds_door().ok_or(NO_STORE)?, repo, kv)
    }
    /// [`Lc::save_batch`] only while field `field` of the record still reads `expect`.
    fn save_batch_if(
        &self,
        repo: &str,
        kv: &Kv,
        field: &str,
        expect: &str,
    ) -> Result<bool, String> {
        batches::save_if(self.rounds_door().ok_or(NO_STORE)?, repo, kv, field, expect)
    }
    /// `show-batch` → (state, version); None when the batch row does not exist or cannot be read.
    fn batch_state(&self, batch_id: &str) -> Option<(String, String)>;
    /// `show-batch` → the state; `Ok(None)` only when the lifecycle says it has no such batch.
    fn batch_state_checked(&self, batch_id: &str) -> Result<Option<String>, String>;
    /// `show-batch` → (pass, phase); phase is empty outside a CI_RUNNING pass.
    fn batch_pass(&self, batch_id: &str) -> Option<(u32, String)>;
    /// `list --batches --batch` → the round's pass rows in pass order, as the lifecycle folded
    /// them (`n`, `verdict`, `runner`); empty when the batch is unknown or unreadable.
    fn batch_passes(&self, batch_id: &str) -> Vec<serde_json::Value>;
    /// `show-batch` → the round's `progress` record; None when absent or unreadable.
    fn batch_progress(&self, batch_id: &str) -> Option<serde_json::Value>;
    fn create_bead(&self, id: &str);
    fn create_bead_in(&self, id: &str, repo: &str);
    /// Records on each member's lifecycle record the integration carrying it (`by`), or that none
    /// does. `only_if_unset` leaves a member already carried as it is and answers `kept <id>`.
    /// Ok carries the verb's output; Err the exit code and output.
    fn set_carrier(
        &self,
        members: &[&str],
        by: Option<&str>,
        only_if_unset: bool,
    ) -> Result<String, (i32, String)>;
    /// `cut` → Ok(version) or Err((rc, output)). `round`: the queue's fields of the round,
    /// written in the cut's own txn (`--round`); only while the rounds are on the store.
    #[allow(clippy::too_many_arguments)]
    fn cut(
        &self,
        batch_id: &str,
        repo: &str,
        head: &str,
        base: &str,
        members: &str,
        actor: &str,
        round: Option<&Kv>,
    ) -> Result<String, (i32, String)>;
    /// `stage` → the batch row written STAGED behind `parent`; no member moves. Ok(version).
    #[allow(clippy::too_many_arguments)]
    fn stage(
        &self,
        batch_id: &str,
        repo: &str,
        head: &str,
        base: &str,
        members: &str,
        parent: &str,
        actor: &str,
    ) -> Result<String, (i32, String)>;
    /// `promote` → STAGED to OPEN at `head`/`base`, every member delivered, in one transaction,
    /// with `round`'s fields when given (see [`Lc::cut`]).
    fn promote(
        &self,
        batch_id: &str,
        head: &str,
        base: &str,
        actor: &str,
        round: Option<&Kv>,
    ) -> Result<(), (i32, String)>;
    fn abandon_batch(
        &self,
        batch_id: &str,
        state: &str,
        version: &str,
        actor: &str,
        reason: &str,
    ) -> Result<(), (i32, String)>;
    /// [`Self::abandon_batch`] for a round that ended with no member red: its members carry no red out of it.
    fn abandon_batch_uncharged(
        &self,
        batch_id: &str,
        state: &str,
        version: &str,
        actor: &str,
        reason: &str,
    ) -> Result<(), (i32, String)> {
        self.abandon_batch(batch_id, state, version, actor, reason)
    }
    #[allow(clippy::too_many_arguments)]
    fn eject_member(
        &self,
        batch_id: &str,
        bead: &str,
        state: &str,
        version: &str,
        actor: &str,
        reason: &str,
        known_red: bool,
    ) -> Result<(), (i32, String)>;
    /// `event batch <id> --expect S --version V --actor A --kind K` (one CAS'd event), with
    /// `round`'s fields when given (see [`Lc::cut`]).
    #[allow(clippy::too_many_arguments)]
    fn batch_event(
        &self,
        batch_id: &str,
        state: &str,
        version: &str,
        actor: &str,
        kind: &str,
        round: Option<&Kv>,
    ) -> Result<(), (i32, String)>;
    /// `show <bead>` → the bead row's (state, version); None when it has no row.
    fn bead_state(&self, bead: &str) -> Option<(String, String)>;
    /// `event bead <id> --expect S --version V --actor A --kind K` (one CAS'd event).
    fn bead_event(
        &self,
        bead: &str,
        state: &str,
        version: &str,
        actor: &str,
        kind: &str,
    ) -> Result<(), (i32, String)>;
    /// `land <id> --expect GREEN --version V --actor A --sha S`.
    fn land_batch(
        &self,
        batch_id: &str,
        version: &str,
        actor: &str,
        sha: &str,
    ) -> Result<(), (i32, String)>;
    /// A reachability probe (one read against the lifecycle database). Err names why.
    fn probe(&self) -> Result<(), String>;
    /// `list --state S`, or `list --live` for no state: the bead rows (with `since`). Err = cannot tell.
    fn bead_rows(&self, state: Option<&str>) -> Result<Vec<LcBeadRow>, String>;
    /// `list --ids`: the rows of the named beads; an id with no row is absent. Err = cannot tell.
    fn bead_rows_of(&self, ids: &[String]) -> Result<Vec<LcBeadRow>, String>;
    /// `list --state S`: the same rows, for a poller that
    /// never reads back its own write. Defaults to the store read.
    fn polled_rows(&self, state: &str) -> Result<Vec<LcBeadRow>, String> {
        self.bead_rows(Some(state))
    }
    /// `list --express`: the id of every bead whose row carries Express. Err = cannot tell.
    fn express_ids(&self) -> Result<Vec<String>, String>;
    /// `show <bead>` → the bead row; None when it has no row or the machine cannot say.
    fn bead_row(&self, bead: &str) -> Option<LcBeadRow>;
    /// `mending event`: one mender outcome or diagnosis for a failure, stamped by the machine.
    fn mending_event(
        &self,
        batch_id: &str,
        pass: u32,
        suite: &str,
        kind: &str,
        actor: &str,
    ) -> Result<(), (i32, String)>;
    /// `mending close-ended`: end every live MENDING row whose batch is already terminal.
    fn mending_close_ended(&self, _actor: &str) -> Result<(), (i32, String)> {
        Ok(())
    }
    /// `mending bind`: the item filed for a failure, which ends in the step that ends the failure.
    fn mending_bind(
        &self,
        _batch: &str,
        _pass: u32,
        _suite: &str,
        _bead: &str,
    ) -> Result<(), (i32, String)> {
        Ok(())
    }
    /// `mending mend`: take the mended tips (`bead:from:to,...`) if the machine's checks hold.
    #[allow(clippy::too_many_arguments)]
    fn mend(
        &self,
        batch_id: &str,
        pass: u32,
        suite: &str,
        members: &str,
        facts: &str,
        fences: &str,
        actor: &str,
    ) -> Result<(), (i32, String)>;
    /// `mending resolved`: the tip a conflict resolution moved `bead` to in `batch`, recorded as a
    /// mend of pass 0 so the round reads one kind of record for a moved member tip.
    fn record_resolution(
        &self,
        batch: &str,
        bead: &str,
        from: &str,
        to: &str,
        actor: &str,
    ) -> Result<(), (i32, String)>;
    /// `mending hold`: opens pass 0's `merge:<bead>` row for a conflict the cut leaves to a mender.
    fn hold_merge(&self, batch: &str, bead: &str, actor: &str) -> Result<(), (i32, String)>;
    /// `mending list --live`: the (pass, suite) of each WAITING or MENDING row of `batch`.
    fn live_mends(&self, batch: &str) -> Result<Vec<(u32, String)>, String>;
    /// `mending list --batch`: every row of `batch`, settled or live.
    fn mendings(&self, batch: &str) -> Result<Vec<lifecycle::mending::MendingRow>, String>;
    /// `mending tips`: each bead's latest mended tip, absent when it was never mended.
    fn mend_tips(&self, batch: &str, beads: &[String]) -> Result<BTreeMap<String, String>, String>;
    /// `mending moves`: each bead's latest mend in `batch`, absent when it was never mended.
    fn mend_moves(
        &self,
        batch: &str,
        beads: &[String],
    ) -> Result<BTreeMap<String, MendMove>, String>;
    /// `requeue-orphans --apply`: return every bead IN_DELIVERY that no open batch names, and
    /// abandon a batch that never began. `running(repo, batch)` says whether a leg unit or
    /// round-vm process of that round is live; such a round has begun and is left open.
    fn requeue_orphans(
        &self,
        _actor: &str,
        _running: &dyn Fn(&str, &str) -> bool,
    ) -> Result<String, (i32, String)> {
        Ok(String::new())
    }
    /// `fact <bead> --kind K --actor A --cause C`: a fact on the bead's lifecycle record.
    fn fact(
        &self,
        bead: &str,
        kind: FactKind,
        actor: &str,
        cause: &str,
    ) -> Result<(), (i32, String)>;
    /// `certify <bead> <tip> pass <detail> <actor>`: record a gate pass at `tip`.
    fn certify(
        &self,
        bead: &str,
        tip: &str,
        detail: &str,
        actor: &str,
    ) -> Result<(), (i32, String)>;
    /// `certify <bead> <tip> submit queue-submit <actor>`: the row reaches SUBMITTED at `tip`, no verdict.
    fn submit_only(&self, bead: &str, tip: &str, actor: &str) -> Result<(), (i32, String)>;
    /// `retip <bead> <tip> <actor> <reason> <evidence> <evidence-tip>`: a REWORK bead held manual,
    /// or an unclaimed READY one, or a SUBMITTED one moved by hand, moves to SUBMITTED at `tip`, no gate verdict. Break-glass: the
    /// machine refuses a move without its provenance, or a REWORK row with no manual hold.
    fn retip(
        &self,
        bead: &str,
        tip: &str,
        actor: &str,
        reason: &str,
        evidence: &str,
        evidence_tip: &str,
    ) -> Result<(), (i32, String)>;
    /// `absolve <bead> <tip> <actor> <reason> <evidence> <evidence-tip>`: withdraw the red recorded
    /// against `tip`. The machine refuses a row whose recorded red is not `tip`, or no provenance.
    fn absolve(
        &self,
        bead: &str,
        tip: &str,
        actor: &str,
        reason: &str,
        evidence: &str,
        evidence_tip: &str,
    ) -> Result<(), (i32, String)>;
    /// One spira-lc call made by a fresh process of the release now in force, never by a
    /// client started before the release was switched. Err carries the call's full message.
    fn fresh_read(&self, _args: &[&str]) -> Result<String, String> {
        Err("no fresh read is available on this lifecycle".into())
    }
    /// `lock show round/<repo>/<batch>`: the round's live lease, `None` when nothing holds it.
    /// Err = cannot tell.
    fn round_lease(&self, repo: &str, batch: &str) -> Result<Option<RoundLease>, String>;
}

/// A live lease on a round, `locks/round/<repo>/<batch>`: who holds it, under which fencing
/// token (`<main>-<sub>`, the form holders pass and unit names carry), and the TTL it has left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundLease {
    pub holder: Option<String>,
    pub token: String,
    pub ttl_left_secs: u64,
}

/// The config documents, through the spira-config library only
/// (law-config-through-the-cli-only): queue never opens, parses or writes either file.
pub trait ConfigStore {
    /// `[repo.<name>]` (mode, base) from `toml`; empty strings when absent.
    fn repo_row(&self, toml: &Path, name: &str) -> Result<(String, String), String>;
    /// Write `[repo.<name>] mode` and `base` (validated, atomic).
    fn set_repo_row(&self, toml: &Path, name: &str, mode: &str, base: &str) -> Result<(), String>;
    /// The check policy registered for `name`: `Err` when it cannot be read, never an absent one.
    fn check_policy(
        &self,
        toml: &Path,
        name: &str,
    ) -> Result<Option<spira_config::check_policy::CheckPolicy>, String>;
    /// The legacy map's land/base columns for `name` (spira_config::legacy_map), atomic.
    fn set_legacy_map_row(
        &self,
        map: &Path,
        name: &str,
        land: &str,
        base: &str,
    ) -> Result<(), String>;
    /// The gate-owned paths registered for `name` (`spira_config::gate_owned`); Err when the
    /// registration cannot be read.
    fn gate_owned(&self, name: &str) -> Result<Vec<String>, String>;
}

pub trait Clock {
    fn now(&self) -> u64;
    /// Epoch milliseconds, for timing a step shorter than `now`'s second.
    fn now_ms(&self) -> u64;
    /// `date -u +%Y%m%dT%H%M%SZ`.
    fn stamp(&self) -> String;
    fn sleep(&self, secs: u64);
}

/// What a release was built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseManifest {
    pub commit: String,
    pub repo: String,
}

pub trait Env {
    fn var(&self, k: &str) -> Option<String>;
    fn pid(&self) -> u32;
    fn read_stdin(&self) -> Result<String, String>;
    fn read_file(&self, p: &Path) -> Result<String, String>;
    /// The running release's MANIFEST.
    fn release_manifest(&self) -> Result<ReleaseManifest, String>;
    /// A registered config key's resolved value; a fake that declares none resolves empty.
    fn config(&self, k: &str) -> Result<String, String> {
        Ok(self.var(k).unwrap_or_default())
    }
    /// The environment the scheduler unit runs under; `Err` names what could not be read.
    fn scheduler_env(&self) -> Result<Vec<(String, String)>, String>;
    /// Makes `env` this process's whole environment, so every child it starts inherits exactly it.
    fn adopt_env(&self, env: &[(String, String)]);
}

pub trait Emit {
    fn out(&self, s: &str);
    fn err(&self, s: &str);
}

/// Everything an operation may touch.
pub struct World<'a> {
    pub git: &'a dyn Git,
    pub bd: &'a dyn Bd,
    pub lib: &'a dyn Lib,
    pub scripts: &'a dyn Scripts,
    pub forge: &'a dyn Forge,
    pub lc: &'a dyn Lc,
    pub config: &'a dyn ConfigStore,
    pub clock: &'a dyn Clock,
    pub env: &'a dyn Env,
    pub io: &'a dyn Emit,
    pub rounds: &'a crate::round_bus::RoundBus,
    pub refs: &'a spira_pub::refs::RefBus,
}

impl World<'_> {
    pub fn out(&self, s: impl AsRef<str>) {
        let mut l = s.as_ref().to_string();
        l.push('\n');
        self.io.out(&l);
    }
    pub fn err(&self, s: impl AsRef<str>) {
        let mut l = s.as_ref().to_string();
        l.push('\n');
        self.io.err(&l);
    }
    pub fn var(&self, k: &str) -> Option<String> {
        self.env.var(k).filter(|v| !v.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Divergence {
    Ancestor,
    Diverged(String),
    CannotCheck(String),
}

/// A member's tip as the lifecycle's mending records give it: the tip before its first mend in the
/// batch, the tip now, and the pass and suite of the mend that moved it last.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct MendMove {
    pub cut: String,
    pub tip: String,
    pub pass: u32,
    pub suite: String,
}
