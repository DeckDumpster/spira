//! # hel.sweep — contract
//!
//! Family C of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/hel-sweep.md`.
//!
//! **Pattern (corrections from the contracts).** A P2 machine, not a P1/P4 tick: the state
//! table is `TRANSITIONS`, and a long leg run as a transient unit ends on its `unit.ran`,
//! recognised by `UnitRan::key_for(NAME)`.
//!
//! ## Tick
//!
//! - **Calendar:** `OnCalendar=*-*-* *:35:00`, `RandomizedDelaySec=300`, `AccuracySec=5min`,
//!   `Persistent=true` (unit file). The jitter is drawn from `Ctx::rand_u64` (`runtime/src/event.rs:335`), so it is
//!   deterministic by seed.
//! - **Catch-up:** an overdue tick fires **once**, not once per missed slot. `Command::Timer` is
//!   memory-only (`runtime/src/event.rs:290-300`), so `last_fired` is carried in an emitted
//!   `hel.sweep.state` event; at boot, `next_after(last_fired) <= now` fires one tick immediately.
//! - **Single-flight:** a tick that finds a pass in flight (carry `pass: Some`) re-arms and does nothing.
//! - **Why P2, not one long effect.** Today the pass is one process for up to 900 s
//!   (`hel/src/lib.rs:42-45`, `hel/src/sweep.rs:169-197`), under `TimeoutStartSec=1200`. One
//!   effect holding a `git` permit for 15 minutes breaks law-an-event-loop-never-blocks and
//!   starves the S3 `git` class. So the pass is a **machine**: one bounded observe per repository,
//!   then one bounded effect per branch. The 900 s budget becomes the pass's **deadline in
//!   carried state**: when `now >= started + 900 s` the machine stops issuing effects and ends the
//!   pass. The remainder waits for the next tick (as `sweep.rs:188-197` does today).
//! - **Scope:** every repository (`Scope::All`). The unit passes no `--queue-only`, although
//!   `hel/src/sweep.rs:18` calls this "the daily straggler sweep: queue-mode repos only".
//!   **Code over doc:** the contract keeps `All`.
//!
//! ## Observe
//!
//! Two probes per repository. No raw re-derivation: claims, states and beads come from the
//! components that own them.
//!
//! 1. `hel.sweep.observe` (per repo, class `git`). Snapshot:
//!    `{repo, halted, base:{landref,landrefs,remote}, branches:[{id, br, tip, ahead, content_on_base, merges_clean, cherry_unapplied, landed_by_subject, has_own_commit, only_stacked_base, base_names, worktree}], orphans:[{id, path, br}], rows:{id→state}, beads:{id→{labels, supersedes}}, holders:{id→why}}`.
//!    - `halted`: `run/world.halted` exists. This replaces `ExecStartPre=world guard`
//!      (`spira_world::halt_stamp_in`). The in-process
//!      precedent is `spira-runtime/src/world.rs:524`. Halted ⇒ the snapshot carries nothing else.
//!    - `base`: `spira_config::repos::landrefs` / `ref_remote` (`hel/src/real.rs:182-194`).
//!    - git facts: `hel/src/git.rs:29-137` (spira_branches, ahead, content_on_base, merges_clean,
//!      cherry, landed_by_subject, worktrees). The `fetch` of the base's remote
//!      (`sweep.rs:221-225`, `git.rs:156`) runs inside this probe, and only when the repo has branches.
//!    - `rows`: **S7 `LcClient` `list`**, which replaces `spira-lc list` (`real.rs:205`,
//!      `spira-store/src/lc_state.rs:195`), plus `state` for LANDED (today `timeout 5 spira-lc
//!      state`, `real.rs:270-279`).
//!    - `beads`: the store's `content` verb. Today this is `bdjson list --all --limit 0` through the
//!      lib.sh seam (`real.rs:199`, `hel/src/seam.rs:74`), and the seam fork itself is `real.rs:153`.
//!    - `holders`: `reap::holder_alive` (pidfiles, `hel/src/reap.rs:135`) plus the row's `working()`
//!      (`reap.rs:178-196`). A store that did not answer means **held**: that is the positive control.
//! 2. `hel.sweep.pr_tip` (class `forge`, deadline 10 s). This is `gh pr view <br> --json
//!    state,headRefOid` (`real.rs:288-300`). It is asked only for a submitted or past-builder bead
//!    after every local check has said no (`sweep.rs:114-121`).
//!
//! ## Decide
//!
//! `hel::sweep::disposition` (`sweep.rs:89-144`) and `act` (`sweep.rs:298-372`), refactored to read
//! the snapshot rather than call `World`. Pure: `(Carry, Snapshot) -> (Carry, Vec<Effect>)`.
//! - **Carry:** `{last_fired, pass: Option<{started}>, walk:{repos_left, live}, tally:{sent, failed, refused}, refused}`;
//!   `walk` and `tally` are memory only.
//! - **Refused:** a failed send, archive or free is not planned again while the branch's tip, row
//!   state and land ref sha stand; each skip counts in `tally.refused`. Orphans are not held back.
//! - **Dispositions:** SendContentLanded, SendOtherPr, ReapSupersededSafe, ReapSquashMerged,
//!   KeepSupersededUnsafe, KeepUnlanded, OrphanNoBead, ArchiveTerminal (`sweep.rs:37-48`). Round
//!   branches and held beads are skipped (`sweep.rs:244-251`).
//! - **Fixtures:** the existing `hel/src/tests.rs` world doubles, and one fixture per disposition
//!   `code()` (`sweep.rs:53-64`).
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `hel.sweep.send` | git | 120 s | `repo:br:tip` | **re-checks the witness mid-send** (`real.rs:230-246`); a path outside `run/worktree` (`reap.rs:342-346`); a failed salvage (`reap.rs:362-364`); CERTIFIED/IN_DELIVERY → `Queued` (`reap.rs:404-406`, another `spira-lc state`); the content fence (`reap.rs:397`). Removes the worktree, the branch, the remote branch (`git.rs:231`) and the `branch:` label (`real.rs:122`, today `bdq` through the seam `seam.rs:84`) |
//! | `hel.sweep.content_on_base` | store | 5 s | `id:merge-tree:<landsha>` | a terminal row or one holding an ask (`sweep.rs:344-347`); today `spira-lc content-on-base` (`real.rs:280-287`) |
//! | `hel.sweep.close_on_land` | store | 5 s | `id:sha` | nothing: a row holding an ask, or not SUBMITTED, CERTIFIED or IN_DELIVERY, is answered ok with no write (`lifecycle_row::landed_record_on`) |
//! | `hel.sweep.archive` | git | 30 s | `repo:refs/archive/<br>:tip` | a read-back that differs from the tip (`sweep.rs:407-428`); on success it chains `hel.sweep.send` with caller `archived` |
//! | `hel.sweep.free_worktree` | git | 120 s | `id:path` | the same witness, fence and salvage rules as `send` (`sweep.rs:313-319`, `reap.rs:331`) |
//! | `hel.sweep.orphan_worktree` | git | 120 s | `id:path` | a branch that still exists, or a held bead (`sweep.rs:256-292`) |
//! | `hel.sweep.prune` | git | 30 s | `repo:pass` | — (`reap.rs:282`; it repairs rather than prunes a live directory) |
//!
//! The tar salvage (`reap.rs:260`) runs inside `send`, `free_worktree` and `orphan_worktree`; it is
//! an allow-listed child. The reap log (`reap.rs:87`) remains those effects' own record.
//!
//! ## Silence
//!
//! An idle tick writes no row and commits no turn: it is `observe` probes (memory-only) and
//! nothing else. That covers a halted world, a repository with no branches, and branches that are
//! all KEEP, SKIP, HELD or refused. `Input::Fire` changes nothing. Today's `KEEP`/`SKIP` lines
//! go to the wide event as counts, not to the journal. `hel.sweep.state` is emitted only when
//! what a restart keeps ([`persisted`]) changed; the walk through the repositories and the tally
//! are noted in memory.
//!
//! A repository's snapshot is held under its [`skip_key`]: while no ref, worktree registration,
//! store row, holder, registry entry or resume cursor moves, the observe answers it with no git,
//! store or forge read, and opens none of its ref or registration files. One that plans nothing is walked past in the same run; one whose acts
//! `refused` holds back is answered. A read git, the store or the forge did not answer is not held. A repository with `spira/*` branches and a remote that
//! misses is fetched and the key taken again. Without a store revision to key on, nothing is skipped; the
//! repository-wide git reads are held all the same ([`hel::sweep::scan_repo_held`]).
//!
//! A pass writes its `pass` row when it opens and when it closes. A restart mid-pass walks again
//! from the first repository.
//!
//! ## Replaces
//!
//! - `spira-straggler-sweep-prod.{service,timer}` and its `ExecStartPre=world guard`.
//! - Its children: `spira-lc` list, show, state, content-on-base and close-on-land; `bash -s
//!   hel.seam.sh` with lib.sh, `bdjson` and `bdq`; `timeout`; `gh`. git and tar stay as children.
//! - Pinned keys (S10): `SPIRA_RUN` (`real.rs:346`), `SPIRA_REAPLOG` (`real.rs:336`),
//!   `SPIRA_SUBMITTED_LABEL` and `SPIRA_GH` (`real.rs:71-72`), `GH_TIMEOUT` (an unregistered key, on
//!   the seam: `seam.rs:64`), `SPIRA_HOME`/`SPIRA_RELEASE` (`main.rs:376`), and
//!   `SPIRA_METRICS_ENDPOINT` (`hel/src/telemetry.rs:9`). The budget `hel.sweep.budget_secs = 900`
//!   is a new key.
//!
//! ## Reverse
//!
//! A release rollback restores the unit and timer. Per task, use `Observe` mode (S4): every act is
//! journaled as `effect.shadowed`, which suits this destructive task. A deleted branch is
//! recoverable from `refs/archive/*` and the salvage patch and tar under `run/`.
//!

use std::collections::BTreeMap;

use runtime::event::{EffectSpec, EventKindTag};
use serde::{Deserialize, Serialize};

use task_kernel::kit::{self, Act, Cadence, Cfg, Decision, Input, Spec, Stub};

pub const NAME: &str = "hel.sweep";
pub const STREAM: &str = "task.hel.sweep";
pub const TICK: EventKindTag = "hel.sweep.tick";
pub const STATE: EventKindTag = "hel.sweep.state";

pub const OBSERVE: &str = "hel.sweep.observe";
pub const PR_TIP: &str = "hel.sweep.pr_tip";
pub const SEND: &str = "hel.sweep.send";
pub const CONTENT_ON_BASE: &str = "hel.sweep.content_on_base";
pub const CLOSE_ON_LAND: &str = "hel.sweep.close_on_land";
pub const ARCHIVE: &str = "hel.sweep.archive";
pub const FREE_WORKTREE: &str = "hel.sweep.free_worktree";
pub const ORPHAN_WORKTREE: &str = "hel.sweep.orphan_worktree";
pub const PRUNE: &str = "hel.sweep.prune";
pub const EFFECTS: &[&str] = &[
    OBSERVE,
    PR_TIP,
    SEND,
    CONTENT_ON_BASE,
    CLOSE_ON_LAND,
    ARCHIVE,
    FREE_WORKTREE,
    ORPHAN_WORKTREE,
    PRUNE,
];

/// The shortest time between two of its ticks.
pub const MIN_GAP_MS: u64 = 90_000;
/// The pass deadline in carried state (900 s); a new key.
pub const BUDGET_KEY: &str = "SPIRA_RUNTIME_HEL_SWEEP_BUDGET_SECS";
/// Milliseconds of rest after each send leg starts.
pub const PACE_KEY: &str = "SPIRA_HEL_PACE_MS";
pub const KEYS: &[&str] = &[
    BUDGET_KEY,
    "SPIRA_RUN",
    "SPIRA_REAPLOG",
    "SPIRA_SUBMITTED_LABEL",
    "SPIRA_GH",
    "SPIRA_GH_TIMEOUT",
    "SPIRA_RELEASE",
    PACE_KEY,
];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 120_000,
    cadence_key: "",
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

/// How long one observe may keep asking git for facts: half its deadline, so the snapshot is
/// built and answered inside it. Branches not reached are judged first on the next observe.
pub const OBSERVE_SLICE: std::time::Duration =
    std::time::Duration::from_millis(SPEC.probe_deadline_ms / 2);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Base {
    pub landref: String,
    pub landrefs: Vec<String>,
    pub remote: String,
    pub sha: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Branch {
    pub id: String,
    pub br: String,
    pub tip: String,
    pub ahead: u32,
    pub content_on_base: bool,
    pub merges_clean: bool,
    pub cherry_unapplied: u32,
    pub landed_by_subject: bool,
    pub has_own_commit: bool,
    pub only_stacked_base: bool,
    pub base_names: Vec<String>,
    pub worktree: Option<String>,
    /// The merged PR's head, asked by the observe only where the rules reach the forge (the
    /// `hel.sweep.pr_tip` read, folded into the per-repo probe).
    pub pr_merged_tip: Option<String>,
    /// The forge read did not answer: gh's exit code and stderr. The branch is judged as unmerged.
    pub pr_failure: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Orphan {
    pub id: String,
    pub path: String,
    pub br: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bead {
    pub labels: Vec<String>,
    pub supersedes: Vec<String>,
}

/// One repository's observe. Halted carries nothing else.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub repo: String,
    pub halted: bool,
    pub base: Base,
    pub branches: Vec<Branch>,
    pub orphans: Vec<Orphan>,
    pub rows: BTreeMap<String, String>,
    /// Live beads holding an ask: their landing cannot be recorded yet.
    pub asking: std::collections::BTreeSet<String>,
    pub beads: BTreeMap<String, Bead>,
    /// A bead whose store did not answer is held (the positive control).
    pub holders: BTreeMap<String, String>,
    /// The repositories still to observe after this one, in registry order: the next probe's
    /// input is the first of them.
    pub repos: Vec<String>,
    /// The branch this observe resumed after, empty from the start.
    pub resumed_after: String,
    /// The last branch judged by an observe its time slice cut, empty when it walked to the end.
    pub cut_at: String,
    /// The repository's branches could not be read.
    pub unread: bool,
    /// The row states or the land ref's sha could not be read: no input can be seen to move.
    pub inputs_unread: bool,
}

impl Snapshot {
    /// The facts a refusal is later judged against: the base and its commit, the row states,
    /// and what a scan resumed after `cursor`, and cut after its `last` branch or not, listed.
    pub fn read_inputs(
        &mut self,
        root: &std::path::Path,
        base: hel::ports::Base,
        cursor: Option<&str>,
        cut: bool,
        last: Option<&str>,
        rows: Result<Vec<spira_store::lc_state::Row>, String>,
    ) {
        let sha = spira_config::git_refs::sha_of(root, &base.landref)
            .or_else(|| hel::git::Git(root).rev_parse(&base.landref))
            .unwrap_or_default();
        self.inputs_unread = rows.is_err() || sha.is_empty();
        let rows = rows.unwrap_or_default();
        self.asking = rows
            .iter()
            .filter(|r| !r.terminal() && r.held("ask"))
            .map(|r| r.bead_id.clone())
            .collect();
        self.rows = rows.into_iter().map(|r| (r.bead_id, r.state)).collect();
        self.base = Base {
            landref: base.landref,
            landrefs: base.landrefs,
            remote: base.remote.unwrap_or_default(),
            sha,
        };
        self.resumed_after = cursor.unwrap_or_default().to_string();
        self.cut_at = last.filter(|_| cut).unwrap_or_default().to_string();
    }

    /// Whether `b` stands as it did when `recorded` failed; an input that could not be read has not moved.
    fn unmoved(&self, recorded: &str, b: &Branch) -> bool {
        self.inputs_unread || recorded == inputs_of(self, &b.id, &b.tip)
    }

    /// Whether this observe would have listed `br` had it existed: only then is its absence "gone".
    fn covers(&self, br: &str) -> bool {
        !self.unread
            && br > self.resumed_after.as_str()
            && (self.cut_at.is_empty() || br <= self.cut_at.as_str())
    }
}

/// `sweep.rs:37-48`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    SendContentLanded,
    SendOtherPr,
    ReapSupersededSafe,
    ReapSquashMerged,
    KeepSupersededUnsafe,
    KeepUnlanded,
    OrphanNoBead,
    ArchiveTerminal,
}

/// The P2 pass machine (T3). `Observing` is read from older journals and never entered: a pass
/// walking between repositories is `Acting` with no job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Observing,
    Acting,
    BudgetSpent,
}

/// `state × event → state`, as data. A tick while `acting` is refused, naming `acting`. A long
/// leg run as a transient unit ends on its `unit.ran` (`UnitRan::key_for(NAME)`).
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Idle, "tick", Phase::Idle),
    (Phase::Idle, "observed:work", Phase::Acting),
    (Phase::Idle, "observed:idle", Phase::Idle),
    (Phase::Acting, "outcome", Phase::Acting),
    (Phase::Acting, "unit.ran", Phase::Acting),
    (Phase::Acting, "done", Phase::Idle),
    (Phase::Acting, "budget", Phase::BudgetSpent),
    (Phase::BudgetSpent, "drained", Phase::Idle),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pass {
    pub started: u64,
}

/// Where a pass is among the repositories. Memory only: after a restart `live` is false, and the
/// pass walks again from the first repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Walk {
    pub repos_left: Vec<String>,
    pub live: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tally {
    pub sent: u32,
    pub failed: u32,
    pub refused: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    pub last_fired: Option<u64>,
    pub pass: Option<Pass>,
    pub walk: Walk,
    pub tally: Tally,
    /// The pass's acts still without an answer, by key: a send leg by `repo:br:tip` (answered
    /// by its unit's `unit.ran`), every other act by `<kind>:<repo>:<id>` (answered by its outcome).
    pub jobs: BTreeMap<String, Job>,
    /// `repo:br` to the [`Job::inputs`] of that branch's last failed act.
    pub refused: BTreeMap<String, String>,
}

/// One act of a pass, kept until it answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    /// The effect that answers it: [`SEND`] (by `unit.ran`), [`ARCHIVE`], [`FREE_WORKTREE`], [`ORPHAN_WORKTREE`].
    pub effect: String,
    pub repo: String,
    pub id: String,
    pub br: String,
    pub tip: String,
    /// Close the bead at the land ref's sha once the send leg ends clean.
    pub close: bool,
    /// `tip|row state|land ref sha` as planned.
    pub inputs: String,
}

/// The [`SEND`] effect's input: one branch's send leg.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Send {
    pub repo: String,
    pub id: String,
    pub br: String,
    pub tip: String,
    pub why: String,
    pub caller: String,
    /// Record `content-on-base` (evidence before deleting) before the leg starts.
    pub proof: bool,
}

/// The input of every other act: one branch or worktree of one repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Target {
    pub repo: String,
    pub id: String,
    pub br: String,
    pub tip: String,
    pub path: String,
}

pub struct HelSweep {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Idle => "idle",
        Phase::Observing => "observing",
        Phase::Acting => "acting",
        Phase::BudgetSpent => "budget_spent",
    }
}

fn budget_ms(cfg: &Cfg) -> Result<u64, String> {
    let raw = cfg
        .get(BUDGET_KEY)
        .ok_or_else(|| format!("{BUDGET_KEY} is read but not declared"))?;
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|s| *s > 0)
        .map(|s| s * 1000)
        .ok_or_else(|| {
            format!("{BUDGET_KEY} must be a positive whole number of seconds, got {raw:?}")
        })
}

/// The snapshot's facts of one branch, as `hel::sweep::judge` reads them.
struct Snap<'a> {
    s: &'a Snapshot,
    b: &'a Branch,
    submitted_label: &'a str,
}

impl hel::sweep::Facts for Snap<'_> {
    fn content_on_base(&self) -> bool {
        self.b.content_on_base
    }
    fn has_bead(&self) -> bool {
        self.s.beads.contains_key(&self.b.id) || self.s.rows.contains_key(&self.b.id)
    }
    fn superseded(&self) -> bool {
        self.s
            .beads
            .get(&self.b.id)
            .is_some_and(|b| !b.supersedes.is_empty())
    }
    fn ahead(&self) -> Option<u64> {
        Some(u64::from(self.b.ahead))
    }
    fn merges_clean(&self) -> bool {
        self.b.merges_clean
    }
    fn terminal(&self) -> bool {
        self.s
            .rows
            .get(&self.b.id)
            .is_some_and(|r| spira_store::lc_state::is_terminal(r))
    }
    fn submitted(&self) -> bool {
        self.s
            .beads
            .get(&self.b.id)
            .is_some_and(|b| b.labels.iter().any(|l| l == self.submitted_label))
            || self
                .s
                .rows
                .get(&self.b.id)
                .is_some_and(|r| spira_store::lc_state::past_builder(r))
    }
    fn tip(&self) -> Option<String> {
        Some(self.b.tip.clone()).filter(|t| !t.is_empty())
    }
    fn pr_merged_tip(&self) -> Option<String> {
        self.b.pr_merged_tip.clone()
    }
    fn landed(&self) -> bool {
        self.s.rows.get(&self.b.id).is_some_and(|r| r == "LANDED")
    }
    fn cherry_unapplied(&self) -> bool {
        self.b.cherry_unapplied > 0
    }
    fn landed_by_subject(&self) -> bool {
        self.b.landed_by_subject
    }
}

fn effect(
    name: &str,
    key: String,
    input: &impl Serialize,
    deadline_ms: u64,
) -> Result<Act, String> {
    Ok(Act {
        name: name.into(),
        key,
        input: serde_json::to_string(input).map_err(|e| e.to_string())?,
        deadline_ms,
        probe: false,
    })
}

fn leg_key(repo: &str, br: &str, tip: &str) -> String {
    format!("{repo}:{br}:{tip}")
}

fn job_key(kind: &str, repo: &str, id: &str) -> String {
    format!("{kind}:{repo}:{id}")
}

/// A failure names the job its request was for, a timeout included, so it is never charged to
/// another branch.
fn name_job(request: &EffectSpec, body: &str) -> String {
    let key = if request.name == SEND {
        serde_json::from_str::<Send>(&request.input)
            .ok()
            .map(|s| leg_key(&s.repo, &s.br, &s.tip))
    } else {
        serde_json::from_str::<Target>(&request.input)
            .ok()
            .map(|t| job_key(&request.name, &t.repo, &t.id))
    };
    key.map_or_else(|| body.to_string(), |k| format!("{body} [{k}]"))
}

fn refusal_key(repo: &str, br: &str) -> String {
    format!("{repo}:{br}")
}

/// What an act on a branch is judged from: a retry needs one of these to have moved.
fn inputs_of(s: &Snapshot, id: &str, tip: &str) -> String {
    format!(
        "{tip}|{}|{}",
        s.rows.get(id).map_or("-", String::as_str),
        s.base.sha
    )
}

fn record_failure(refused: &mut BTreeMap<String, String>, j: &Job) {
    if j.effect != ORPHAN_WORKTREE {
        refused.insert(refusal_key(&j.repo, &j.br), j.inputs.clone());
    }
}

fn send_leg(
    jobs: &mut BTreeMap<String, Job>,
    s: &Snapshot,
    b: &Branch,
    caller: &str,
    proof: bool,
    close: bool,
    inputs: String,
) -> Result<Act, String> {
    jobs.insert(
        leg_key(&s.repo, &b.br, &b.tip),
        Job {
            effect: SEND.into(),
            repo: s.repo.clone(),
            id: b.id.clone(),
            br: b.br.clone(),
            tip: b.tip.clone(),
            close,
            inputs,
        },
    );
    let why = if caller == "archived" {
        "archived".to_string()
    } else {
        format!("landed in {}", s.base.landref)
    };
    effect(
        SEND,
        format!("{}:{}:{}", s.repo, b.br, b.tip),
        &Send {
            repo: s.repo.clone(),
            id: b.id.clone(),
            br: b.br.clone(),
            tip: b.tip.clone(),
            why,
            caller: caller.into(),
            proof,
        },
        120_000,
    )
}

fn job(
    jobs: &mut BTreeMap<String, Job>,
    kind: &str,
    t: &Target,
    inputs: String,
) -> Result<Act, String> {
    jobs.insert(
        job_key(kind, &t.repo, &t.id),
        Job {
            effect: kind.into(),
            repo: t.repo.clone(),
            id: t.id.clone(),
            br: t.br.clone(),
            tip: t.tip.clone(),
            close: false,
            inputs,
        },
    );
    effect(
        kind,
        format!("{}:{}:{}:{}:{}:{kind}", t.repo, t.id, t.br, t.tip, t.path),
        t,
        if kind == ARCHIVE { 30_000 } else { 120_000 },
    )
}

/// One repository's acts: `hel::sweep::judge` per branch (round branches and held beads
/// skipped), then the orphaned worktrees. Also answers how many branches `refused` held back.
fn plan_labelled(
    label: &str,
    s: &Snapshot,
    refused: &BTreeMap<String, String>,
    jobs: &mut BTreeMap<String, Job>,
) -> Result<(Vec<Act>, u64), String> {
    use hel::sweep::Disp;
    let mut acts = vec![];
    let mut held_back = 0;
    for b in &s.branches {
        if b.id.starts_with("round-") || s.holders.contains_key(&b.id) {
            continue;
        }
        let inputs = inputs_of(s, &b.id, &b.tip);
        if refused
            .get(&refusal_key(&s.repo, &b.br))
            .is_some_and(|r| s.unmoved(r, b))
        {
            held_back += 1;
            continue;
        }
        let target = Target {
            repo: s.repo.clone(),
            id: b.id.clone(),
            br: b.br.clone(),
            tip: b.tip.clone(),
            path: b.worktree.clone().unwrap_or_default(),
        };
        let terminal = s
            .rows
            .get(&b.id)
            .is_some_and(|r| spira_store::lc_state::is_terminal(r));
        let landed = s.rows.get(&b.id).is_some_and(|r| r == "LANDED");
        match hel::sweep::judge(&Snap {
            s,
            b,
            submitted_label: label,
        }) {
            Disp::KeepUnlanded => {}
            // Kept, not attempted and refused: lifting the hold moves nothing a refusal is judged from.
            Disp::SendContentLanded | Disp::SendOtherPr | Disp::ReapSquashMerged
                if s.asking.contains(&b.id) => {}
            Disp::KeepSupersededUnsafe => {
                if b.worktree.is_some() {
                    acts.push(job(jobs, FREE_WORKTREE, &target, inputs)?);
                }
            }
            Disp::OrphanNoBead | Disp::ArchiveTerminal => {
                acts.push(job(jobs, ARCHIVE, &target, inputs)?)
            }
            Disp::SendContentLanded => {
                let ahead = u64::from(b.ahead);
                if !landed
                    && hel::sweep::needs_evidence(
                        ahead,
                        terminal,
                        || b.has_own_commit,
                        || b.only_stacked_base,
                        || !b.base_names.is_empty(),
                    )
                {
                    continue;
                }
                acts.push(send_leg(
                    jobs,
                    s,
                    b,
                    "hel",
                    ahead > 0 && !terminal,
                    true,
                    inputs,
                )?);
            }
            Disp::SendOtherPr | Disp::ReapSquashMerged => {
                acts.push(send_leg(jobs, s, b, "hel", false, true, inputs)?)
            }
            Disp::ReapSupersededSafe => {
                acts.push(send_leg(jobs, s, b, "hel", false, false, inputs)?)
            }
        }
    }
    for o in &s.orphans {
        if s.holders.contains_key(&o.id) {
            continue;
        }
        acts.push(job(
            jobs,
            ORPHAN_WORKTREE,
            &Target {
                repo: s.repo.clone(),
                id: o.id.clone(),
                br: o.br.clone(),
                tip: String::new(),
                path: o.path.clone(),
            },
            String::new(),
        )?);
    }
    Ok((acts, held_back))
}

fn observe_next(repo: &str) -> Act {
    Act {
        name: OBSERVE.into(),
        key: OBSERVE.into(),
        input: repo.into(),
        deadline_ms: SPEC.probe_deadline_ms,
        probe: true,
    }
}

/// After an answer: while jobs remain, wait; once the repository's are all in, prune it and
/// observe the next repository, or end the pass.
fn settle(mut next: Carry, repo: &str, mut acts: Vec<Act>) -> Result<(Carry, Vec<Act>), String> {
    if !next.jobs.is_empty() {
        return Ok((next, acts));
    }
    if !repo.is_empty() {
        acts.push(effect(
            PRUNE,
            format!("{repo}:prune"),
            &Target {
                repo: repo.into(),
                ..Target::default()
            },
            30_000,
        )?);
    }
    if next.pass.is_some() && !next.walk.live {
        next.walk.live = true;
        acts.push(observe_next(""));
    } else if next.pass.is_some() && !next.walk.repos_left.is_empty() {
        let r = next.walk.repos_left.remove(0);
        acts.push(observe_next(&r));
    } else {
        next.phase = Phase::Idle;
        next.pass = None;
        next.walk = Walk::default();
    }
    Ok((next, acts))
}

/// The job an outcome of `effect` answers, and whether that is certain: the one `body` names, or
/// the only one in flight. Otherwise the first, which ends a wait but is recorded against nothing.
/// A body naming a job no longer carried answers none.
fn answered_job(jobs: &BTreeMap<String, Job>, effect: &str, body: &str) -> Option<(String, bool)> {
    let of_effect = || {
        jobs.iter()
            .filter(|(_, j)| j.effect == effect)
            .map(|(k, _)| k)
    };
    if let Some(k) =
        of_effect().find(|k| body.trim() == k.as_str() || body.contains(&format!("[{k}]")))
    {
        return Some((k.clone(), true));
    }
    if body.trim_end().ends_with(']') {
        return None;
    }
    let first = of_effect().next()?;
    Some((first.clone(), of_effect().nth(1).is_none()))
}

/// An answer to a pass past its budget issues nothing, but a failure is still counted and recorded.
fn drain(carry: &mut Carry, input: &Input<Snapshot>) {
    let (key, failed) = match input {
        Input::Ran(r) => (
            r.key_for(NAME),
            !matches!(r.exit, runtime::units::Exit::Code(0 | 2)),
        ),
        // A send's good outcome is only its leg starting.
        Input::Outcome { effect, ok, body } if !(*ok && effect == SEND) => {
            match answered_job(&carry.jobs, effect, body) {
                Some((k, certain)) => (Some(k), certain && !ok),
                None => (None, false),
            }
        }
        _ => (None, false),
    };
    if let Some(j) = key.and_then(|k| carry.jobs.remove(&k)).filter(|_| failed) {
        carry.tally.failed += 1;
        record_failure(&mut carry.refused, &j);
    }
}

/// `disposition` and `act` over the snapshot rather than `World`.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    if let Input::Lost(lost) = input {
        let request = EffectSpec::keyed(
            lost.name.clone(),
            lost.key.clone(),
            lost.input.clone(),
            lost.deadline_ms,
        );
        let body = name_job(&request, runtime::engine::LOST_AT_RESTART);
        return decide(
            cfg,
            carry,
            &Input::Outcome {
                effect: lost.name.clone(),
                ok: false,
                body,
            },
            now_ms,
        );
    }
    let in_pass = matches!(carry.phase, Phase::Acting | Phase::Observing) && carry.pass.is_some();
    if in_pass && !matches!(input, Input::Fire) {
        let started = carry.pass.as_ref().map_or(now_ms, |p| p.started);
        let budget = budget_ms(cfg)?;
        if now_ms >= started + budget {
            // A pass far past its budget whose answers never came is forgotten, not waited on.
            let mut spent = Carry {
                phase: Phase::BudgetSpent,
                pass: None,
                walk: Walk::default(),
                ..carry.clone()
            };
            drain(&mut spent, input);
            let next = if now_ms >= started + 2 * budget {
                Carry {
                    phase: Phase::Idle,
                    ..spent
                }
            } else {
                spent
            };
            if matches!(input, Input::Observed(_)) && next.phase == Phase::Idle {
                return decide(cfg, &next, input, now_ms);
            }
            return Ok((next, vec![]));
        }
    }
    // With no pass open, a job still carried is one the budget left behind, whichever tick came since.
    if carry.pass.is_none()
        && carry.phase != Phase::Acting
        && matches!(input, Input::Ran(_) | Input::Outcome { .. })
    {
        let mut next = carry.clone();
        drain(&mut next, input);
        if next != *carry {
            return Ok((next, vec![]));
        }
    }
    match input {
        Input::Fire if carry.phase == Phase::Acting && !carry.jobs.is_empty() => Err(format!(
            "{NAME}: a tick in state acting: {} act(s) of the pass have not answered",
            carry.jobs.len()
        )),
        Input::Fire => Ok((carry.clone(), vec![])),
        // Single-flight: the tick's observation while a pass acts changes nothing.
        Input::Observed(_) if carry.phase == Phase::Acting && !carry.jobs.is_empty() => {
            Ok((carry.clone(), vec![]))
        }
        Input::Observed(s) if s.halted => Ok((carry.clone(), vec![])),
        Input::Observed(s) => {
            let mut next = carry.clone();
            if carry.phase == Phase::BudgetSpent {
                next.phase = Phase::Idle;
            }
            let continuing =
                matches!(next.phase, Phase::Acting | Phase::Observing) && next.pass.is_some();
            if !continuing {
                next.jobs.clear();
            }
            next.refused.retain(|key, inputs| {
                match key.split_once(':').filter(|(repo, _)| *repo == s.repo) {
                    Some((_, br)) => s
                        .branches
                        .iter()
                        .find(|b| b.br == br)
                        .map_or(!s.covers(br), |b| s.unmoved(inputs, b)),
                    None => true,
                }
            });
            let mut jobs = BTreeMap::new();
            let (acts, held_back) = plan_labelled(
                cfg.get("SPIRA_SUBMITTED_LABEL").map_or("", String::as_str),
                s,
                &next.refused,
                &mut jobs,
            )?;
            next.tally.refused += held_back;
            // A cut observe is continued by the walk itself: the cursor it parked wakes nobody.
            let left: Vec<String> = (!s.cut_at.is_empty())
                .then(|| s.repo.clone())
                .into_iter()
                .chain(s.repos.iter().cloned())
                .collect();
            if continuing {
                next.walk = Walk {
                    repos_left: left.clone(),
                    live: true,
                };
            }
            if acts.is_empty() {
                if continuing {
                    return settle(next, "", vec![]);
                }
                // Nothing here; the remaining repositories are observed in turn, unjournaled.
                return Ok(match left.first() {
                    Some(r) => (
                        if next.phase == Phase::Observing {
                            Carry {
                                phase: Phase::Idle,
                                ..next
                            }
                        } else {
                            next
                        },
                        vec![observe_next(r)],
                    ),
                    None => (
                        if next.phase == Phase::Observing {
                            Carry {
                                phase: Phase::Idle,
                                ..next
                            }
                        } else {
                            next
                        },
                        vec![],
                    ),
                });
            }
            if !continuing {
                next.pass = Some(Pass { started: now_ms });
                next.walk = Walk {
                    repos_left: left,
                    live: true,
                };
                next.last_fired = Some(now_ms);
            }
            next.phase = Phase::Acting;
            next.jobs = jobs;
            Ok((next, acts))
        }
        Input::Lost(_) => unreachable!("a lost effect is a named failure before this match"),
        Input::Ran(r) => {
            let key = r
                .key_for(NAME)
                .ok_or_else(|| format!("{NAME}: a unit that is not this task's: {:?}", r.handle))?;
            let Some(j) = carry.jobs.get(&key).cloned() else {
                return match carry.phase {
                    Phase::Acting => {
                        Err(format!("{NAME}: in state acting no leg {key} is in flight"))
                    }
                    _ => Ok((carry.clone(), vec![])),
                };
            };
            let mut next = carry.clone();
            next.jobs.remove(&key);
            let mut acts = vec![];
            match r.exit {
                runtime::units::Exit::Code(0) => {
                    next.tally.sent += 1;
                    next.refused.remove(&refusal_key(&j.repo, &j.br));
                    if j.close {
                        acts.push(effect(
                            CLOSE_ON_LAND,
                            format!("{}:{}", j.id, j.tip),
                            &Target {
                                repo: j.repo.clone(),
                                id: j.id.clone(),
                                br: j.br.clone(),
                                tip: j.tip.clone(),
                                path: String::new(),
                            },
                            5_000,
                        )?);
                    }
                }
                // Queued behind a certification: neither sent nor failed.
                runtime::units::Exit::Code(2) => {}
                _ => {
                    next.tally.failed += 1;
                    record_failure(&mut next.refused, &j);
                }
            }
            settle(next, &j.repo, acts)
        }
        // A send's outcome is its leg starting; the leg answers by `unit.ran`.
        Input::Outcome {
            effect: e,
            ok: true,
            ..
        } if e == SEND => Ok((carry.clone(), vec![])),
        Input::Outcome {
            effect: e,
            ok: false,
            body,
        } if e == SEND => {
            let Some((key, certain)) = answered_job(&carry.jobs, SEND, body) else {
                return Ok((carry.clone(), vec![]));
            };
            let mut next = carry.clone();
            let j = next.jobs.remove(&key).unwrap_or_default();
            next.tally.failed += 1;
            if certain {
                record_failure(&mut next.refused, &j);
            }
            settle(next, &j.repo, vec![])
        }
        Input::Outcome {
            effect: e,
            ok,
            body,
        } if [ARCHIVE, FREE_WORKTREE, ORPHAN_WORKTREE].contains(&e.as_str()) => {
            let Some((key, certain)) = answered_job(&carry.jobs, e, body) else {
                return match carry.phase {
                    Phase::Acting => Err(format!("{NAME}: in state acting no {e} is in flight")),
                    _ => Ok((carry.clone(), vec![])),
                };
            };
            let mut next = carry.clone();
            let j = next.jobs.remove(&key).unwrap_or_default();
            let mut acts = vec![];
            if *ok {
                next.refused.remove(&refusal_key(&j.repo, &j.br));
            }
            match (*ok, e.as_str()) {
                (true, ARCHIVE) => {
                    // Parked and read back: only now is the branch reaped.
                    let b = Branch {
                        id: j.id.clone(),
                        br: j.br.clone(),
                        tip: j.tip.clone(),
                        ..Branch::default()
                    };
                    let s = Snapshot {
                        repo: j.repo.clone(),
                        ..Snapshot::default()
                    };
                    acts.push(send_leg(
                        &mut next.jobs,
                        &s,
                        &b,
                        "archived",
                        false,
                        false,
                        j.inputs.clone(),
                    )?);
                }
                (true, _) => next.tally.sent += 1,
                (false, _) => {
                    next.tally.failed += 1;
                    if certain {
                        record_failure(&mut next.refused, &j);
                    }
                }
            }
            settle(next, &j.repo, acts)
        }
        Input::Outcome { effect: e, .. }
            if e == CLOSE_ON_LAND || e == PRUNE || e == CONTENT_ON_BASE || e == PR_TIP =>
        {
            Ok((carry.clone(), vec![]))
        }
        Input::Outcome { effect: e, .. } => Err(format!(
            "{NAME}: in state {} an outcome of {e} is not expected",
            phase_name(carry.phase)
        )),
    }
}

/// What the observe reads off the disk: the holder records, the repository map and each worktree directory.
pub fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    let mut files = vec![];
    files.extend(
        hel::reap::HOLDER_RECORDS
            .iter()
            .map(|p| s.run_dir().join(p)),
    );
    files.extend(task_kernel::dirs::repo_map_files(s));
    files.extend(task_kernel::dirs::worktree_dirs(s));
    files
}

/// When the tick must run again: the open pass's budget end.
pub fn due(cfg: &Cfg, carry: &Carry, _snap: &Snapshot, _now_ms: u64) -> Option<u64> {
    carry
        .pass
        .as_ref()
        .zip(budget_ms(cfg).ok())
        .map(|(p, budget)| p.started + budget)
}

/// A pass the budget stopped is resumed at once by the tick this arms, so the branches it left are judged by a fresh pass.
pub fn due_on(carry: &Carry, now_ms: u64) -> Option<u64> {
    (carry.phase == Phase::BudgetSpent).then_some(now_ms)
}

/// What of a carry a restart keeps: a change outside it is noted in memory and writes nothing.
pub fn persisted(carry: &Carry) -> Carry {
    Carry {
        walk: Walk::default(),
        tally: Tally::default(),
        ..carry.clone()
    }
}

/// The failure of a pass whose repository's bead read the store did not answer.
pub fn store_failure(repo: &str, store_text: &str) -> String {
    format!("{NAME}: {repo}: the store did not answer the branch read: {store_text}")
}

/// The pinned values the runners read.
pub struct Pinned {
    pub submitted_label: String,
    pub gh: String,
    pub gh_timeout: String,
    pub pace: std::time::Duration,
}

impl Pinned {
    pub fn read(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Pinned, String> {
        Ok(Pinned {
            submitted_label: get("SPIRA_SUBMITTED_LABEL")?,
            gh: get("SPIRA_GH")?,
            gh_timeout: get("SPIRA_GH_TIMEOUT")?,
            pace: std::time::Duration::from_millis(
                get(PACE_KEY)?.trim().parse::<u64>().map_err(|e| {
                    format!("{PACE_KEY} must be a whole number of milliseconds: {e}")
                })?,
            ),
        })
    }
}

/// A registered repository's checkout by name.
fn root_of(real: &hel::real::Real, repo: &str) -> Result<std::path::PathBuf, String> {
    real.repos()
        .into_iter()
        .find(|r| r.name == repo)
        .and_then(|r| r.root)
        .ok_or_else(|| format!("repository {repo:?} has no configured checkout — refusing"))
}

/// The hel world `hel.sweep` reads and acts through: [`crate::hel_reap_stale::world_with`] with the
/// pinned forge program and timeout.
pub fn world(
    run: &std::path::Path,
    release: &str,
    lc: &spira_store::lc_call::LcClient,
    p: &Pinned,
    registry_under: impl FnOnce(&std::path::Path) -> spira_config::repos::Registry,
) -> Result<hel::real::Real, String> {
    Ok(
        crate::hel_reap_stale::world_with(run, release, lc, registry_under)?
            .with_gh(&p.gh, &p.gh_timeout),
    )
}

/// Every input of a repository's observe: git's ([`spira_config::git_refs::repository_key`]), the
/// store's lifecycle, readiness and planning revision, the holder pidfiles, the registry entry, its
/// base and the resume cursor. `None` when one cannot be told, and the repository is observed.
fn skip_key(
    real: &hel::real::Real,
    r: &hel::ports::Repo,
    root: &std::path::Path,
    base: Option<&hel::ports::Base>,
    label: &str,
    store_rev: Option<u64>,
) -> Option<String> {
    use hel::ports::World;
    let git = spira_config::git_refs::repository_key(root)?;
    let holders = hel::reap::holders_stamp(&real.run())?;
    Some(format!(
        "{git}|{}|{holders}|{r:?}|{base:?}|{label}|{:?}|{}",
        store_rev?,
        real.resume_after(&r.name),
        hel::sweep::forge_epoch()
    ))
}

const SNAPSHOT_QUESTION: &str = "hel.sweep snapshot";

fn plans_nothing(label: &str, snap: &Snapshot) -> Result<bool, String> {
    Ok(
        plan_labelled(label, snap, &BTreeMap::new(), &mut BTreeMap::new())?
            .0
            .is_empty(),
    )
}

/// The runner of [`OBSERVE`]: the reads of one repository (`hel::sweep::scan_repo_held`, git and
/// the fetch in-process through hel; the store over the socket), starting at `repo`, the first
/// registered one when it is empty, and the names of the repositories after the one answered.
/// Repositories unmoved since a snapshot that plans nothing are walked past; when every one left is, or the
/// walk has used half its slice, the answer is a snapshot naming no repository. `store_rev` is the
/// revision the store's rows last changed at, `None` when it cannot be told.
pub fn observe(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
    refs: &spira_pub::refs::RefBus,
    p: &Pinned,
    repo: &str,
    store_rev: Option<u64>,
) -> Result<String, String> {
    use hel::ports::World;
    let json = |s: &Snapshot| serde_json::to_string(s).map_err(|e| e.to_string());
    if real.run().join("world.halted").exists() {
        return json(&Snapshot {
            halted: true,
            ..Snapshot::default()
        });
    }
    let names: Vec<hel::ports::Repo> = real.repos();
    let at = if repo.trim().is_empty() {
        0
    } else {
        names
            .iter()
            .position(|r| r.name == repo.trim())
            .ok_or_else(|| format!("repository {repo:?} is not registered — refusing"))?
    };
    let after = |i: usize| {
        names
            .iter()
            .skip(i)
            .map(|r| r.name.clone())
            .collect::<Vec<_>>()
    };
    let began = real.now();
    for (i, r) in names.iter().enumerate().skip(at) {
        if i > at && real.now().saturating_duration_since(began) >= OBSERVE_SLICE / 2 {
            return json(&Snapshot {
                unread: true,
                repos: after(i),
                ..Snapshot::default()
            });
        }
        real.forget();
        if let Some(mut snap) = observe_repo(real, lc, refs, p, r, store_rev)? {
            snap.repos = after(i + 1);
            return json(&snap);
        }
    }
    json(&Snapshot {
        unread: true,
        ..Snapshot::default()
    })
}

/// One repository's snapshot, or `None` when it is walked past.
fn observe_repo(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
    refs: &spira_pub::refs::RefBus,
    p: &Pinned,
    r: &hel::ports::Repo,
    store_rev: Option<u64>,
) -> Result<Option<Snapshot>, String> {
    use hel::ports::World;
    // A repository the pass cannot read is skipped, as today: its snapshot carries nothing.
    let unread = || Snapshot {
        repo: r.name.clone(),
        unread: true,
        ..Snapshot::default()
    };
    let Some(root) = r.root.as_deref() else {
        return Ok(Some(unread()));
    };
    let base = real.base(root);
    // Taken before the reads, so a change that lands during them is read again.
    let take = || skip_key(real, r, root, base.as_ref(), &p.submitted_label, store_rev);
    // A miss reads nothing here and holds nothing.
    let held_at = |key: &Option<String>| {
        key.as_ref().and_then(|k| {
            spira_config::git_refs::held::<Snapshot>(root, SNAPSHOT_QUESTION, k, || {
                Err(String::new())
            })
            .ok()
        })
    };
    let answer = |held: Snapshot| {
        Ok(if plans_nothing(&p.submitted_label, &held)? {
            None
        } else {
            Some(held)
        })
    };
    let mut key = take();
    if let Some(held) = held_at(&key) {
        return answer(held);
    }
    // Told from the ref files; where they cannot say, the scan lists and fetches itself.
    let tips = spira_config::git_refs::spira_tips(root);
    if let Some((remote, landref)) = base
        .as_ref()
        .and_then(|b| Some((b.remote.as_deref()?, &b.landref)))
    {
        if tips.as_ref().is_some_and(|t| !t.is_empty()) {
            refs.fetching(&r.name, root, landref, || hel::git::Git(root).fetch(remote));
            key = take();
            if let Some(held) = held_at(&key) {
                return answer(held);
            }
        }
    }
    let cursor = real.resume_after(&r.name);
    let hel::sweep::Scan {
        base,
        branches,
        orphans,
        cut,
        complete,
    } = match hel::sweep::scan_repo_held(
        real,
        root,
        &p.submitted_label,
        tips.is_none(),
        cursor.as_deref(),
        OBSERVE_SLICE,
    ) {
        Ok(scan) => scan,
        Err(hel::sweep::ScanError::Skip(_)) => return Ok(Some(unread())),
        Err(hel::sweep::ScanError::Store(e)) => return Err(store_failure(&r.name, &e)),
    };
    let mut snap = Snapshot {
        repo: r.name.clone(),
        ..Snapshot::default()
    };
    park_cursor(real, &r.name, cut, branches.last().map(|b| b.br.as_str()));
    let ids: Vec<String> = branches
        .iter()
        .map(|b| b.id.clone())
        .chain(orphans.iter().map(|o| o.id.clone()))
        .collect();
    let rows = spira_store::lc_state::list_ids_on(lc, &ids).map_err(|e| e.to_string());
    snap.read_inputs(
        root,
        base,
        cursor.as_deref(),
        cut,
        branches.last().map(|b| b.br.as_str()),
        rows,
    );
    for b in branches {
        if let Some(why) = &b.held {
            snap.holders.insert(b.id.clone(), why.clone());
        }
        if !b.labels.is_empty() || b.superseded {
            snap.beads.insert(
                b.id.clone(),
                Bead {
                    labels: b.labels.clone(),
                    supersedes: if b.superseded {
                        vec!["supersedes".into()]
                    } else {
                        vec![]
                    },
                },
            );
        }
        snap.branches.push(Branch {
            ahead: b
                .ahead
                .unwrap_or(u64::from(u32::MAX))
                .min(u64::from(u32::MAX)) as u32,
            content_on_base: b.content_on_base,
            merges_clean: b.merges_clean,
            cherry_unapplied: u32::from(b.cherry_unapplied),
            landed_by_subject: b.landed_by_subject,
            has_own_commit: b.has_own_commit,
            only_stacked_base: b.only_stacked_base,
            base_names: if b.base_names {
                vec![b.id.clone()]
            } else {
                vec![]
            },
            worktree: b.worktree.map(|w| w.display().to_string()),
            pr_merged_tip: b.pr_merged_tip,
            pr_failure: b.pr_failure.map(|f| f.to_string()),
            id: b.id,
            br: b.br,
            tip: b.tip,
        });
    }
    for o in orphans {
        if let Some(why) = &o.held {
            snap.holders.insert(o.id.clone(), why.clone());
        }
        snap.orphans.push(Orphan {
            id: o.id,
            path: o.path.display().to_string(),
            br: o.br,
        });
    }
    if cursor.is_some() && !cut {
        clear_cursor_when_idle(real, &p.submitted_label, &snap)?;
    }
    // Only a whole read of the whole repository, with every question answered, is held.
    if complete && !real.unanswered() && !cut && cursor.is_none() && !snap.inputs_unread {
        if let Some(k) = &key {
            let _ = spira_config::git_refs::held(root, SNAPSHOT_QUESTION, k, || Ok(snap.clone()));
        }
    }
    Ok(Some(snap))
}

/// An observe cut by its time slice resumes after the last branch it judged. One that walked to
/// the end moves an existing cursor onto that last branch, so the prune finds nothing after it and clears it.
pub fn park_cursor(real: &hel::real::Real, repo: &str, cut: bool, last_judged: Option<&str>) {
    use hel::ports::World;
    if let Some(last) = last_judged.filter(|_| cut || real.resume_after(repo).is_some()) {
        real.set_resume_after(repo, Some(last));
    }
}

/// The prune ends a repository's pass: its cursor is cleared unless a branch sorts after it, which
/// only a cut observe left unjudged (an observe that walked to the end has none to leave).
pub fn clear_cursor_when_walked(real: &hel::real::Real, repo: &str, root: &std::path::Path) {
    use hel::ports::World;
    let unwalked = real.resume_after(repo).is_some_and(|c| {
        hel::git::Git(root)
            .spira_branches()
            .iter()
            .any(|b| b.as_str() > c.as_str())
    });
    if !unwalked {
        real.set_resume_after(repo, None);
    }
}

/// Branches sort by refname, so a cursor is a position: a branch sent since is gone, the cursor still holds.
pub fn past_cursor(br: &str, cursor: Option<&str>) -> bool {
    cursor.is_none_or(|c| br > c)
}

/// A resumed repository with nothing left to act on will issue no prune, so the cursor is cleared here.
pub fn clear_cursor_when_idle(
    real: &hel::real::Real,
    label: &str,
    snap: &Snapshot,
) -> Result<(), String> {
    use hel::ports::World;
    // The observe holds no carry: a repository with only refused acts left clears on its next observe.
    if plan_labelled(label, snap, &BTreeMap::new(), &mut BTreeMap::new())?
        .0
        .is_empty()
    {
        real.set_resume_after(&snap.repo, None);
    }
    Ok(())
}

/// Record that the pass handled `br`; the cursor only moves forward, so an act that answers late cannot pull it back.
pub fn mark_handled(real: &hel::real::Real, repo: &str, br: &str) {
    use hel::ports::World;
    if real.resume_after(repo).is_none_or(|c| c.as_str() < br) {
        real.set_resume_after(repo, Some(br));
    }
}

/// The runner of [`PR_TIP`]: the merged PR's head for one branch (`gh pr view`, hel's one
/// forge child), for an operator or the simulator; the observe folds the same read in.
pub fn pr_tip(real: &hel::real::Real, input: &str) -> Result<String, String> {
    use hel::ports::World;
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    Ok(real
        .pr_merged_tip(&root_of(real, &t.repo)?, &t.br)
        .unwrap_or_default())
}

/// The runner of [`SEND`]: the witness re-checked, the content-on-base evidence recorded
/// first when asked, then the leg (`hel reap-landed-branch`, the verified deletion) started
/// as a transient unit named for `repo:br:tip`; it ends on that unit's `unit.ran`.
pub fn send(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
    units: Option<&dyn runtime::units::Units>,
    p: &Pinned,
    release: &str,
    input: &str,
) -> Result<String, String> {
    use hel::ports::World;
    let units = units.ok_or("no unit manager configured")?;
    let s: Send = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let root = root_of(real, &s.repo)?;
    if let Some(held) = real.witness(&s.id) {
        return Err(format!(
            "{}: {held} (mid-send) — {}",
            s.id,
            leg_key(&s.repo, &s.br, &s.tip)
        ));
    }
    if s.proof {
        let base = real
            .base(&root)
            .ok_or_else(|| format!("{}: the land ref does not resolve", s.repo))?;
        let sha = hel::git::Git(&root)
            .rev_parse(&base.landref)
            .unwrap_or_default();
        evidence_before_delete(lc, &s.id, &sha)?;
    }
    let started = start_leg(units, release, &real.run(), &root, &s)?;
    mark_handled(real, &s.repo, &s.br);
    real.rest(p.pace);
    Ok(started)
}

/// The leg's unit: `hel` is the release's own binary by absolute path (a transient unit has no
/// `PATH` to find it on), under the environment `hel reap-landed-branch` resolves its world from.
fn start_leg(
    units: &dyn runtime::units::Units,
    release: &str,
    run: &std::path::Path,
    root: &std::path::Path,
    s: &Send,
) -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let hel = spira_config::release_env::release_root(Some(release))?
        .join("bin")
        .join("hel");
    if !hel
        .metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    {
        return Err(format!(
            "{}: {} is not an executable file — refusing to send",
            s.id,
            hel.display()
        ));
    }
    let home = std::env::var("HOME").map_err(|_| {
        "HOME is not set — hel reads its pinned tool environment from it; there is no fallback"
            .to_string()
    })?;
    let mut env = spira_config::release_env::child_path_env(
        Some(release),
        Some(&home),
        &spira_config::process::cfg("SPIRA_PATH")?,
    )?;
    env.extend([
        ("SPIRA_RUN".to_string(), run.display().to_string()),
        ("HOME".to_string(), home),
    ]);
    if let Ok(spec) = spira_config::process::spec() {
        env.push((spira_config::process::TOML_ENV.to_string(), spec));
    }
    let argv = vec![
        hel.display().to_string(),
        "reap-landed-branch".into(),
        s.id.clone(),
        s.br.clone(),
        root.display().to_string(),
        s.why.clone(),
        s.caller.clone(),
    ];
    let unit = runtime::units::UnitSpec {
        task: NAME.into(),
        key: leg_key(&s.repo, &s.br, &s.tip),
        argv,
        env,
        cwd: Some(root.to_path_buf()),
    };
    runtime::units::effect(
        units,
        runtime::units::UNIT_START,
        &serde_json::to_string(&unit).map_err(|e| e.to_string())?,
    )
}

/// The runner of [`CONTENT_ON_BASE`]: the evidence verb on its own, for one branch.
pub fn content_on_base(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
    input: &str,
) -> Result<String, String> {
    use hel::ports::World;
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let root = root_of(real, &t.repo)?;
    let base = real
        .base(&root)
        .ok_or_else(|| format!("{}: the land ref does not resolve", t.repo))?;
    let sha = hel::git::Git(&root)
        .rev_parse(&base.landref)
        .unwrap_or_default();
    record_content_on_base(lc, &t.id, &sha).map(|_| String::new())
}

fn record_content_on_base(
    lc: &spira_store::lc_call::LcClient,
    id: &str,
    land_sha: &str,
) -> Result<spira_store::lifecycle_row::LandedRecord, String> {
    spira_store::lifecycle_row::content_on_base_on(lc, id, &format!("merge-tree:{land_sha}"), "hel")
}

/// The branch is what brings the sweep back: deleted while its row holds an ask, the landing is never recorded.
fn evidence_before_delete(
    lc: &spira_store::lc_call::LcClient,
    id: &str,
    land_sha: &str,
) -> Result<(), String> {
    match record_content_on_base(lc, id, land_sha)? {
        spira_store::lifecycle_row::LandedRecord::Nothing { state }
            if !spira_store::lc_state::is_terminal(&state) =>
        {
            Err(format!(
                "{id}: {state} and holding an ask — branch kept until it is lifted"
            ))
        }
        _ => Ok(()),
    }
}

fn record_landed(
    lc: &spira_store::lc_call::LcClient,
    id: &str,
    sha: &str,
) -> Result<String, String> {
    use spira_store::lifecycle_row::{landed_record_on, LandedRecord};
    Ok(match landed_record_on(lc, id, sha, "hel")? {
        LandedRecord::Recorded => "recorded".into(),
        LandedRecord::Nothing { state } => format!("nothing to record ({state})"),
    })
}

/// The runner of [`CLOSE_ON_LAND`]: record the landing of a handed-on bead at the land ref's sha.
pub fn close_on_land(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
    input: &str,
) -> Result<String, String> {
    use hel::ports::World;
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let root = root_of(real, &t.repo)?;
    let base = real
        .base(&root)
        .ok_or_else(|| format!("{}: the land ref does not resolve", t.repo))?;
    record_landed(lc, &t.id, &land_sha(&root, &base.landref))
}

/// Empty when neither the ref files nor git can say; git is asked only when the files cannot.
fn land_sha(root: &std::path::Path, landref: &str) -> String {
    spira_config::git_refs::sha_of(root, landref)
        .or_else(|| hel::git::Git(root).rev_parse(landref))
        .unwrap_or_default()
}

/// The runner of [`ARCHIVE`]: park the tip at `refs/archive/<br>` and read it back; answers
/// with the job key so the send leg chains.
pub fn archive(real: &hel::real::Real, input: &str) -> Result<String, String> {
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    hel::sweep::archive_tip(&root_of(real, &t.repo)?, &t.br, &t.tip)?;
    Ok(format!("{ARCHIVE}:{}:{}", t.repo, t.id))
}

/// The runner of [`FREE_WORKTREE`] and [`ORPHAN_WORKTREE`]: `reap::destroy_worktree` through
/// the hel world (fence, witnesses, salvage); answers with the job key.
pub fn destroy_worktree(real: &hel::real::Real, kind: &str, input: &str) -> Result<String, String> {
    hel::reap::with_actor(&format!("spira-runtime {kind}"), || {
        destroy_worktree_unnamed(real, kind, input)
    })
}

fn destroy_worktree_unnamed(
    real: &hel::real::Real,
    kind: &str,
    input: &str,
) -> Result<String, String> {
    use hel::ports::World;
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let root = root_of(real, &t.repo)?;
    if kind == ORPHAN_WORKTREE && hel::git::Git(&root).branch_exists(&t.br) {
        return Err(format!(
            "{}: branch {} exists again — not an orphan",
            t.id, t.br
        ));
    }
    let why = if kind == ORPHAN_WORKTREE {
        format!("orphan: branch {} is gone", t.br)
    } else {
        format!("branch {} kept as superseded; worktree freed", t.id)
    };
    if real.destroy_worktree(&t.id, std::path::Path::new(&t.path), &root, &why) {
        if kind == FREE_WORKTREE {
            mark_handled(real, &t.repo, &t.br);
        }
        Ok(format!("{kind}:{}:{}", t.repo, t.id))
    } else {
        Err(format!(
            "{}: worktree {} was not removed — see {}",
            t.id,
            t.path,
            real.reaplog_path().display()
        ))
    }
}

/// The runner of [`PRUNE`]: `git worktree prune` on one repository.
pub fn prune(real: &hel::real::Real, input: &str) -> Result<String, String> {
    hel::reap::with_actor(&format!("spira-runtime {PRUNE}"), || {
        prune_unnamed(real, input)
    })
}

fn prune_unnamed(real: &hel::real::Real, input: &str) -> Result<String, String> {
    use hel::ports::World;
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let root = root_of(real, &t.repo)?;
    real.prune(&root);
    clear_cursor_when_walked(real, &t.repo, &root);
    Ok(format!("pruned {}", t.repo))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("phase"),
    runtime::rows::Part::Field("last_fired"),
    runtime::rows::Part::Field("pass"),
    runtime::rows::Part::Field("tally"),
    runtime::rows::Part::Map {
        name: "jobs",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "refused",
        drop: &[],
    },
];

impl Stub for HelSweep {
    type Snapshot = Snapshot;
    type Carry = Carry;
    const SPEC: Spec = SPEC;
    const ROWS: &'static [runtime::rows::Part] = ROW_PARTS;

    fn from_cfg(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Self, String> {
        Ok(HelSweep {
            cadence: Cadence::Every(MIN_GAP_MS),
            cfg: kit::configure(KEYS, get)?,
        })
    }

    fn cadence(&self) -> &Cadence {
        &self.cadence
    }

    fn cfg(&self) -> &Cfg {
        &self.cfg
    }

    fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
        decide(cfg, carry, input, now_ms)
    }

    fn catch_up(_: &Carry, _: u64, _: &Cadence) -> Option<String> {
        None
    }

    fn failure_body(request: &EffectSpec, body: &str) -> String {
        name_job(request, body)
    }

    fn persisted(carry: &Carry) -> Carry {
        persisted(carry)
    }

    fn due_after(cfg: &Cfg, carry: &Carry, snapshot: &Snapshot, now_ms: u64) -> Option<u64> {
        due(cfg, carry, snapshot, now_ms)
    }

    fn due_on(_: &Cfg, carry: &Carry, _: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
        due_on(carry, now_ms)
    }
}

impl HelSweep {
    pub fn boot() -> (&'static str, &'static str, runtime::event::EventKind) {
        kit::boot::<HelSweep>()
    }

    pub fn registration(self) -> runtime::event::Registration {
        <Self as Stub>::registration(self)
    }
}

impl runtime::event::Handler for HelSweep {
    fn interests(&self) -> &[EventKindTag] {
        static INTERESTS: [EventKindTag; 5] = kit::interests(TICK);
        &INTERESTS
    }

    fn handle(
        &self,
        ctx: &runtime::event::Ctx,
        view: &runtime::event::Projection,
        ev: &runtime::event::Event,
    ) -> Vec<runtime::event::Command> {
        kit::handle(self, ctx, view, ev)
    }
}

/// The hel world `hel.sweep` acts through: the hel world with the pinned forge program.
pub fn sweep_world(e: &impl crate::Host) -> Result<hel::real::Real, String> {
    world(
        e.run_dir(),
        &crate::pinned("SPIRA_RELEASE")?,
        &crate::lc(e),
        &Pinned::read(&crate::pinned)?,
        |home| e.held_registry(e.run_dir(), home),
    )
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn refs(&self) -> &spira_pub::refs::RefBus;
    fn units(&self) -> Option<&dyn runtime::units::Units>;
}

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn refs(&self) -> &spira_pub::refs::RefBus {
        unreachable!("no row is run here")
    }
    fn units(&self) -> Option<&dyn runtime::units::Units> {
        None
    }
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["lifecycle/", "planning/", "readiness/", "deliveries/"],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: HelSweep::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<HelSweep, S>,
        files,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest],
        topics: &[
            task_kernel::topics::LAND_REF_TOPICS,
            task_kernel::topics::SPIRA_BRANCH_TOPICS,
            spira_pub::topics::WORLD_STATE,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| {
                observe(
                    &sweep_world(e)?,
                    &crate::lc(e),
                    e.refs(),
                    &Pinned::read(&crate::pinned)?,
                    &s.input,
                    store_view::shared().and_then(|v| v.claim_rev()),
                )
            }),
            (PR_TIP, |e, _, s| pr_tip(&sweep_world(e)?, &s.input)),
            (SEND, |e, _, s| {
                send(
                    &sweep_world(e)?,
                    &crate::lc(e),
                    e.units(),
                    &Pinned::read(&crate::pinned)?,
                    &crate::pinned("SPIRA_RELEASE")?,
                    &s.input,
                )
            }),
            (CONTENT_ON_BASE, |e, _, s| {
                content_on_base(&sweep_world(e)?, &crate::lc(e), &s.input)
            }),
            (CLOSE_ON_LAND, |e, _, s| {
                close_on_land(&sweep_world(e)?, &crate::lc(e), &s.input)
            }),
            (ARCHIVE, |e, _, s| archive(&sweep_world(e)?, &s.input)),
            (FREE_WORKTREE, |e, _, s| {
                destroy_worktree(&sweep_world(e)?, FREE_WORKTREE, &s.input)
            }),
            (ORPHAN_WORKTREE, |e, _, s| {
                destroy_worktree(&sweep_world(e)?, ORPHAN_WORKTREE, &s.input)
            }),
            (PRUNE, |e, _, s| prune(&sweep_world(e)?, &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<HelSweep, S>,
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("hel.sweep.archive", runtime::pools::EffectClass::Git),
    (
        "hel.sweep.close_on_land",
        runtime::pools::EffectClass::Store,
    ),
    (
        "hel.sweep.content_on_base",
        runtime::pools::EffectClass::Store,
    ),
    ("hel.sweep.free_worktree", runtime::pools::EffectClass::Git),
    ("hel.sweep.observe", runtime::pools::EffectClass::Store),
    (
        "hel.sweep.orphan_worktree",
        runtime::pools::EffectClass::Git,
    ),
    ("hel.sweep.pr_tip", runtime::pools::EffectClass::Forge),
    ("hel.sweep.prune", runtime::pools::EffectClass::Git),
    ("hel.sweep.send", runtime::pools::EffectClass::Git),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::units::{Exit, UnitHandle, UnitRan};

    const BUDGET_MS: u64 = 100_000;

    fn cfg() -> Cfg {
        [
            (BUDGET_KEY, "100"),
            ("SPIRA_RUN", "run"),
            ("SPIRA_REAPLOG", "log"),
            ("SPIRA_SUBMITTED_LABEL", "in-review"),
            ("SPIRA_GH", "gh"),
            ("SPIRA_GH_TIMEOUT", "5"),
            ("SPIRA_RELEASE", "rel"),
            (PACE_KEY, "0"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn branch(id: &str) -> Branch {
        Branch {
            id: id.into(),
            br: format!("spira/{id}"),
            tip: format!("tip-{id}"),
            ..Branch::default()
        }
    }

    fn bead(supersedes: &[&str], labels: &[&str]) -> Bead {
        Bead {
            labels: labels.iter().map(|s| s.to_string()).collect(),
            supersedes: supersedes.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn snap(branches: Vec<Branch>, rows: &[(&str, &str)]) -> Snapshot {
        Snapshot {
            repo: "r".into(),
            base: Base {
                landref: "main".into(),
                sha: "base-sha".into(),
                ..Base::default()
            },
            branches,
            rows: rows
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Snapshot::default()
        }
    }

    fn observe_at(carry: &Carry, s: Snapshot, now: u64) -> (Carry, Vec<Act>) {
        decide(&cfg(), carry, &Input::Observed(s), now).unwrap()
    }

    fn observe(s: Snapshot) -> (Carry, Vec<Act>) {
        observe_at(&Carry::default(), s, 1_000)
    }

    fn names(acts: &[Act]) -> Vec<&str> {
        acts.iter().map(|a| a.name.as_str()).collect()
    }

    fn leg(acts: &[Act]) -> Send {
        let a = acts.iter().find(|a| a.name == SEND).expect("a send leg");
        serde_json::from_str(&a.input).unwrap()
    }

    fn job_of(effect: &str, id: &str, br: &str, tip: &str) -> (String, Job) {
        let key = if effect == SEND {
            leg_key("r", br, tip)
        } else {
            job_key(effect, "r", id)
        };
        (
            key,
            Job {
                effect: effect.into(),
                repo: "r".into(),
                id: id.into(),
                br: br.into(),
                tip: tip.into(),
                close: effect == SEND,
                inputs: "in".into(),
            },
        )
    }

    fn acting(jobs: Vec<(String, Job)>) -> Carry {
        Carry {
            phase: Phase::Acting,
            pass: Some(Pass { started: 1_000 }),
            walk: Walk {
                repos_left: vec![],
                live: true,
            },
            jobs: jobs.into_iter().collect(),
            ..Carry::default()
        }
    }

    fn ran(key: &str, exit: Exit) -> Input<Snapshot> {
        Input::Ran(UnitRan {
            handle: UnitHandle::of(NAME, key).unwrap(),
            exit,
            duration_ms: 0,
        })
    }

    fn outcome(effect: &str, ok: bool, body: &str) -> Input<Snapshot> {
        Input::Outcome {
            effect: effect.into(),
            ok,
            body: body.into(),
        }
    }

    fn step(carry: &Carry, input: Input<Snapshot>, now: u64) -> (Carry, Vec<Act>) {
        decide(&cfg(), carry, &input, now).unwrap()
    }

    #[test_id(t41408w)]
    #[test]
    fn a_branch_whose_content_is_on_the_base_is_sent_with_its_row_closed_and_a_pass_opened() {
        let mut b = branch("a");
        b.content_on_base = true;
        let (c, acts) = observe(snap(vec![b], &[("a", "SUBMITTED")]));
        assert_eq!(names(&acts), [SEND]);
        let s = leg(&acts);
        assert_eq!(
            (s.why.as_str(), s.caller.as_str(), s.proof, s.tip.as_str()),
            ("landed in main", "hel", false, "tip-a")
        );
        assert_eq!(
            (acts[0].key.as_str(), acts[0].deadline_ms),
            ("r:spira/a:tip-a", 120_000)
        );
        assert_eq!(c.phase, Phase::Acting);
        assert_eq!(c.pass, Some(Pass { started: 1_000 }));
        assert_eq!(c.last_fired, Some(1_000));
        assert!(c.jobs["r:spira/a:tip-a"].close);
    }

    #[test_id(th7rbl5)]
    #[test]
    fn a_branch_ahead_of_the_base_with_a_commit_of_its_own_is_sent_with_proof_and_one_without_is_not(
    ) {
        let mut own = branch("own");
        own.content_on_base = true;
        own.ahead = 2;
        own.has_own_commit = true;
        let mut bare = branch("bare");
        bare.content_on_base = true;
        bare.ahead = 2;
        let (_, acts) = observe(snap(
            vec![own, bare],
            &[("own", "SUBMITTED"), ("bare", "SUBMITTED")],
        ));
        assert_eq!(acts.len(), 1);
        let s = leg(&acts);
        assert_eq!((s.id.as_str(), s.proof), ("own", true));
    }

    #[test_id(t813qny)]
    #[test]
    fn a_branch_with_no_evidence_but_a_landed_row_is_sent() {
        let mut b = branch("a");
        b.content_on_base = true;
        b.ahead = 2;
        let (_, acts) = observe(snap(vec![b], &[("a", "LANDED")]));
        assert_eq!(names(&acts), [SEND]);
    }

    #[test_id(t8bva1s)]
    #[test]
    fn a_bead_holding_an_ask_is_neither_sent_nor_planned_again() {
        let mut b = branch("a");
        b.content_on_base = true;
        let mut s = snap(vec![b], &[("a", "SUBMITTED")]);
        s.asking.insert("a".into());
        let (c, acts) = observe(s);
        assert!(acts.is_empty());
        assert_eq!(c.phase, Phase::Idle);
    }

    #[test_id(t6eijuq)]
    #[test]
    fn a_round_branch_and_a_held_bead_are_skipped_whatever_their_disposition() {
        let mut round = branch("round-1");
        round.content_on_base = true;
        let mut held = branch("held");
        held.content_on_base = true;
        let mut s = snap(vec![round, held], &[("held", "SUBMITTED")]);
        s.holders.insert("held".into(), "pid".into());
        assert!(observe(s).1.is_empty());
    }

    #[test_id(tstk2dp)]
    #[test]
    fn a_row_landed_by_another_pr_is_sent_and_one_whose_commits_are_unproven_is_archived() {
        let (_, acts) = observe(snap(vec![branch("a")], &[("a", "LANDED")]));
        assert_eq!(names(&acts), [SEND]);
        let mut unproven = branch("u");
        unproven.cherry_unapplied = 1;
        let (c, acts) = observe(snap(vec![unproven], &[("u", "LANDED")]));
        assert_eq!(names(&acts), [ARCHIVE]);
        assert_eq!(acts[0].deadline_ms, 30_000);
        assert_eq!(c.jobs[&job_key(ARCHIVE, "r", "u")].effect, ARCHIVE);
        let mut by_subject = branch("s");
        by_subject.cherry_unapplied = 1;
        by_subject.landed_by_subject = true;
        assert_eq!(
            names(&observe(snap(vec![by_subject], &[("s", "LANDED")])).1),
            [SEND]
        );
    }

    #[test_id(tqogv6w)]
    #[test]
    fn a_superseded_branch_with_nothing_of_its_own_is_reaped_without_closing_the_row() {
        let mut s = snap(vec![branch("a")], &[("a", "WORKING")]);
        s.beads.insert("a".into(), bead(&["b"], &[]));
        let (c, acts) = observe(s);
        assert_eq!(names(&acts), [SEND]);
        assert!(!c.jobs["r:spira/a:tip-a"].close);
    }

    #[test_id(tno31b4)]
    #[test]
    fn a_superseded_branch_that_merges_clean_frees_its_worktree_and_is_kept_without_one() {
        let mut with_tree = branch("a");
        with_tree.ahead = 1;
        with_tree.merges_clean = true;
        with_tree.worktree = Some("w/a".into());
        let mut without = branch("b");
        without.ahead = 1;
        without.merges_clean = true;
        let mut s = snap(
            vec![with_tree, without],
            &[("a", "WORKING"), ("b", "WORKING")],
        );
        s.beads.insert("a".into(), bead(&["x"], &[]));
        s.beads.insert("b".into(), bead(&["x"], &[]));
        let (_, acts) = observe(s);
        assert_eq!(names(&acts), [FREE_WORKTREE]);
        let t: Target = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!((t.id.as_str(), t.path.as_str()), ("a", "w/a"));
    }

    #[test_id(tsydlto)]
    #[test]
    fn a_submitted_branch_whose_merged_pr_head_is_its_tip_is_reaped_and_a_different_head_keeps_it()
    {
        let mut merged = branch("m");
        merged.pr_merged_tip = Some("tip-m".into());
        let mut other = branch("o");
        other.pr_merged_tip = Some("elsewhere".into());
        let mut s = snap(vec![merged, other], &[("m", "WORKING"), ("o", "WORKING")]);
        s.beads.insert("m".into(), bead(&[], &["in-review"]));
        s.beads.insert("o".into(), bead(&[], &["in-review"]));
        let (c, acts) = observe(s);
        assert_eq!(acts.len(), 1);
        assert_eq!(leg(&acts).id, "m");
        assert!(c.jobs["r:spira/m:tip-m"].close);
    }

    #[test_id(txwabrj)]
    #[test]
    fn a_branch_with_no_bead_is_archived_and_one_with_a_live_row_is_kept() {
        let (_, acts) = observe(snap(vec![branch("none")], &[]));
        assert_eq!(names(&acts), [ARCHIVE]);
        let (c, acts) = observe(snap(vec![branch("live")], &[("live", "WORKING")]));
        assert!(acts.is_empty());
        assert_eq!(c, Carry::default());
    }

    #[test_id(tbwp95v)]
    #[test]
    fn a_terminal_row_that_nothing_else_names_is_archived() {
        let (_, acts) = observe(snap(vec![branch("d")], &[("d", "DROPPED")]));
        assert_eq!(names(&acts), [ARCHIVE]);
    }

    #[test_id(t8uth4x)]
    #[test]
    fn an_orphaned_worktree_is_freed_unless_its_bead_is_held() {
        let mut s = snap(vec![], &[]);
        s.orphans = vec![
            Orphan {
                id: "o1".into(),
                path: "w/o1".into(),
                br: "spira/o1".into(),
            },
            Orphan {
                id: "o2".into(),
                path: "w/o2".into(),
                br: "spira/o2".into(),
            },
        ];
        s.holders.insert("o2".into(), "pid".into());
        let (_, acts) = observe(s);
        assert_eq!(names(&acts), [ORPHAN_WORKTREE]);
        assert_eq!(acts[0].deadline_ms, 120_000);
    }

    #[test_id(t49kecz)]
    #[test]
    fn an_observe_that_plans_nothing_walks_on_to_the_next_repository_with_a_probe() {
        let mut s = snap(vec![], &[]);
        s.repos = vec!["next".into(), "after".into()];
        let (c, acts) = observe(s);
        assert_eq!(c, Carry::default());
        assert_eq!(acts.len(), 1);
        assert_eq!(
            (acts[0].name.as_str(), acts[0].input.as_str(), acts[0].probe),
            (OBSERVE, "next", true)
        );
    }

    #[test_id(ts4ifiw)]
    #[test]
    fn a_pass_remembers_the_repositories_still_to_walk_and_a_cut_observe_continues_in_its_own_repo()
    {
        let mut b = branch("a");
        b.content_on_base = true;
        let mut s = snap(vec![b], &[("a", "SUBMITTED")]);
        s.repos = vec!["next".into()];
        s.cut_at = "spira/a".into();
        let (c, _) = observe(s);
        assert_eq!(c.walk.repos_left, ["r", "next"]);
        assert!(c.walk.live);
    }

    #[test_id(tfdoot9)]
    #[test]
    fn a_halted_world_changes_nothing() {
        let mut s = snap(vec![], &[]);
        s.halted = true;
        let carry = Carry {
            last_fired: Some(3),
            ..Carry::default()
        };
        assert_eq!(observe_at(&carry, s, 9), (carry, vec![]));
    }

    #[test_id(tab3d2j)]
    #[test]
    fn an_observe_while_acts_are_unanswered_changes_nothing_and_a_tick_is_refused() {
        let busy = acting(vec![job_of(ARCHIVE, "a", "spira/a", "t")]);
        let mut b = branch("z");
        b.content_on_base = true;
        assert_eq!(
            observe_at(&busy, snap(vec![b], &[]), 2_000),
            (busy.clone(), vec![])
        );
        let e = decide(&cfg(), &busy, &Input::Fire, 2_000).unwrap_err();
        assert!(e.contains("acting"), "{e}");
        let idle = Carry::default();
        assert_eq!(step(&idle, Input::Fire, 0), (idle, vec![]));
    }

    #[test_id(tcp6f6r)]
    #[test]
    fn a_clean_leg_closes_the_row_prunes_the_repository_and_ends_the_pass() {
        let busy = acting(vec![job_of(SEND, "a", "spira/a", "t1")]);
        let (c, acts) = step(&busy, ran("r:spira/a:t1", Exit::Code(0)), 2_000);
        assert_eq!(names(&acts), [CLOSE_ON_LAND, PRUNE]);
        assert_eq!((acts[0].key.as_str(), acts[0].deadline_ms), ("a:t1", 5_000));
        assert_eq!(
            (acts[1].key.as_str(), acts[1].deadline_ms),
            ("r:prune", 30_000)
        );
        assert_eq!(c.tally.sent, 1);
        assert_eq!((c.phase, c.pass, c.jobs.len()), (Phase::Idle, None, 0));
    }

    #[test_id(tqqor8h)]
    #[test]
    fn a_clean_leg_of_a_job_that_does_not_close_asks_only_for_the_prune() {
        let mut j = job_of(SEND, "a", "spira/a", "t1");
        j.1.close = false;
        let (_, acts) = step(&acting(vec![j]), ran("r:spira/a:t1", Exit::Code(0)), 2_000);
        assert_eq!(names(&acts), [PRUNE]);
    }

    #[test_id(t4nvgca)]
    #[test]
    fn a_leg_queued_behind_a_certification_is_neither_sent_nor_failed() {
        let busy = acting(vec![job_of(SEND, "a", "spira/a", "t1")]);
        let (c, _) = step(&busy, ran("r:spira/a:t1", Exit::Code(2)), 2_000);
        assert_eq!((c.tally.sent, c.tally.failed, c.refused.len()), (0, 0, 0));
        assert!(c.jobs.is_empty());
    }

    #[test_id(tabrpg2)]
    #[test]
    fn a_failed_leg_is_counted_and_not_planned_again_until_the_tip_moves() {
        let busy = acting(vec![job_of(SEND, "a", "spira/a", "tip-a")]);
        let (c, _) = step(&busy, ran("r:spira/a:tip-a", Exit::Code(1)), 2_000);
        assert_eq!(c.tally.failed, 1);
        assert_eq!(c.refused.get("r:spira/a").map(String::as_str), Some("in"));
        let mut b = branch("a");
        b.content_on_base = true;
        let s = snap(vec![b.clone()], &[]);
        let held = Carry {
            refused: [("r:spira/a".to_string(), "tip-a|-|base-sha".to_string())].into(),
            ..Carry::default()
        };
        let (c2, acts) = observe_at(&held, s.clone(), 3_000);
        assert!(acts.is_empty());
        assert_eq!(c2.tally.refused, 1);
        b.tip = "tip-new".into();
        let (_, acts) = observe_at(&held, snap(vec![b], &[]), 3_000);
        assert_eq!(names(&acts), [SEND]);
    }

    #[test_id(taflyux)]
    #[test]
    fn a_leg_that_ends_clean_clears_its_refusal() {
        let mut busy = acting(vec![job_of(SEND, "a", "spira/a", "t1")]);
        busy.refused.insert("r:spira/a".into(), "old".into());
        let (c, _) = step(&busy, ran("r:spira/a:t1", Exit::Code(0)), 2_000);
        assert!(c.refused.is_empty());
    }

    #[test_id(tdaka69)]
    #[test]
    fn a_send_outcome_that_started_is_ignored_and_one_that_failed_ends_its_job() {
        let busy = acting(vec![job_of(SEND, "a", "spira/a", "t1")]);
        assert_eq!(
            step(&busy, outcome(SEND, true, "started"), 2_000),
            (busy.clone(), vec![])
        );
        let (c, acts) = step(&busy, outcome(SEND, false, "refused [r:spira/a:t1]"), 2_000);
        assert_eq!(c.tally.failed, 1);
        assert!(c.refused.contains_key("r:spira/a"));
        assert_eq!(names(&acts), [PRUNE]);
    }

    #[test_id(t8m93h1)]
    #[test]
    fn a_failure_that_names_no_job_among_several_ends_one_wait_but_records_no_refusal() {
        let busy = acting(vec![
            job_of(ARCHIVE, "a", "spira/a", "t1"),
            job_of(ARCHIVE, "b", "spira/b", "t2"),
        ]);
        let (c, acts) = step(&busy, outcome(ARCHIVE, false, "who knows"), 2_000);
        assert_eq!((c.tally.failed, c.jobs.len(), c.refused.len()), (1, 1, 0));
        assert!(acts.is_empty());
    }

    #[test_id(tfs4a4m)]
    #[test]
    fn an_archive_that_was_read_back_chains_the_send_of_the_parked_branch() {
        let busy = acting(vec![job_of(ARCHIVE, "a", "spira/a", "t1")]);
        let (c, acts) = step(
            &busy,
            outcome(ARCHIVE, true, &job_key(ARCHIVE, "r", "a")),
            2_000,
        );
        assert_eq!(names(&acts), [SEND]);
        let s = leg(&acts);
        assert_eq!(
            (s.why.as_str(), s.caller.as_str(), s.proof),
            ("archived", "archived", false)
        );
        assert!(!c.jobs["r:spira/a:t1"].close);
        assert!(!c.jobs.contains_key(&job_key(ARCHIVE, "r", "a")));
    }

    #[test_id(to0okcd)]
    #[test]
    fn a_freed_worktree_counts_as_sent_and_a_refused_one_as_failed_without_charging_an_orphan() {
        let busy = acting(vec![job_of(FREE_WORKTREE, "a", "spira/a", "t1")]);
        let (c, acts) = step(&busy, outcome(FREE_WORKTREE, true, ""), 2_000);
        assert_eq!((c.tally.sent, names(&acts)), (1, vec![PRUNE]));
        let orphan = acting(vec![job_of(ORPHAN_WORKTREE, "o", "spira/o", "")]);
        let (c, _) = step(&orphan, outcome(ORPHAN_WORKTREE, false, ""), 2_000);
        assert_eq!((c.tally.failed, c.refused.len()), (1, 0));
    }

    #[test_id(tc7h0s6)]
    #[test]
    fn an_outcome_no_job_in_a_pass_awaits_is_refused_and_a_late_one_after_the_pass_is_ignored() {
        let busy = acting(vec![job_of(SEND, "a", "spira/a", "t1")]);
        assert!(decide(&cfg(), &busy, &outcome(ARCHIVE, true, ""), 2_000).is_err());
        let idle = Carry::default();
        assert_eq!(
            step(&idle, outcome(ARCHIVE, true, ""), 2_000),
            (idle.clone(), vec![])
        );
        assert_eq!(step(&idle, outcome(PRUNE, true, ""), 2_000), (idle, vec![]));
        assert!(decide(&cfg(), &busy, &outcome("other", true, ""), 2_000).is_err());
    }

    #[test_id(tsm1a5r)]
    #[test]
    fn a_unit_that_is_not_this_tasks_is_refused() {
        let busy = acting(vec![]);
        let foreign = Input::Ran(UnitRan {
            handle: UnitHandle::of("another", "k").unwrap(),
            exit: Exit::Code(0),
            duration_ms: 0,
        });
        assert!(decide(&cfg(), &busy, &foreign, 2_000)
            .unwrap_err()
            .contains("not this task's"));
        let e = decide(&cfg(), &busy, &ran("r:spira/zz:t", Exit::Code(0)), 2_000).unwrap_err();
        assert!(e.contains("no leg"), "{e}");
    }

    #[test_id(tg8wb6u)]
    #[test]
    fn a_leg_lost_at_restart_is_charged_to_the_branch_it_was_for() {
        let busy = acting(vec![job_of(SEND, "a", "spira/a", "t1")]);
        let lost = Act {
            name: SEND.into(),
            key: "r:spira/a:t1".into(),
            input: serde_json::to_string(&Send {
                repo: "r".into(),
                br: "spira/a".into(),
                tip: "t1".into(),
                ..Send::default()
            })
            .unwrap(),
            deadline_ms: 1,
            probe: false,
        };
        let (c, _) = step(&busy, Input::Lost(lost), 2_000);
        assert_eq!(c.tally.failed, 1);
        assert!(c.refused.contains_key("r:spira/a"));
    }

    #[test_id(t57yme0)]
    #[test]
    fn a_pass_past_its_budget_issues_nothing_and_counts_a_failure_that_answers_late() {
        let busy = acting(vec![job_of(SEND, "a", "spira/a", "t1")]);
        let (c, acts) = step(&busy, ran("r:spira/a:t1", Exit::Code(1)), 1_000 + BUDGET_MS);
        assert!(acts.is_empty());
        assert_eq!(
            (c.phase, c.pass.is_some(), c.tally.failed),
            (Phase::BudgetSpent, false, 1)
        );
        assert!(c.refused.contains_key("r:spira/a"));
        assert_eq!(due_on(&c, 7), Some(7));
    }

    #[test_id(towowlf)]
    #[test]
    fn a_pass_far_past_its_budget_whose_answers_never_came_is_forgotten() {
        let busy = acting(vec![job_of(SEND, "a", "spira/a", "t1")]);
        let (c, _) = step(&busy, outcome(PRUNE, true, ""), 1_000 + 2 * BUDGET_MS);
        assert_eq!(c.phase, Phase::Idle);
        assert_eq!(due_on(&c, 7), None);
    }

    #[test_id(tfxcixz)]
    #[test]
    fn a_pass_inside_its_budget_is_not_cut_short() {
        let busy = acting(vec![job_of(SEND, "a", "spira/a", "t1")]);
        let (c, _) = step(
            &busy,
            ran("r:spira/a:t1", Exit::Code(0)),
            1_000 + BUDGET_MS - 1,
        );
        assert_eq!(c.tally.sent, 1);
        assert_ne!(c.phase, Phase::BudgetSpent);
    }

    #[test_id(tcrlqyo)]
    #[test]
    fn a_budget_that_is_not_positive_seconds_refuses_an_answer_in_a_pass() {
        let mut c = cfg();
        c.insert(BUDGET_KEY.into(), "0".into());
        let busy = acting(vec![]);
        let e = decide(&c, &busy, &outcome(PRUNE, true, ""), 5).unwrap_err();
        assert!(e.contains("positive whole number"), "{e}");
    }

    #[test_id(tudn29f)]
    #[test]
    fn the_next_tick_is_asked_for_at_the_open_passs_budget_end_and_never_without_a_pass() {
        let busy = acting(vec![]);
        assert_eq!(
            due(&cfg(), &busy, &Snapshot::default(), 0),
            Some(1_000 + BUDGET_MS)
        );
        assert_eq!(
            due(&cfg(), &Carry::default(), &Snapshot::default(), 0),
            None
        );
    }

    #[test_id(t9xnqak)]
    #[test]
    fn what_a_restart_keeps_leaves_out_the_walk_and_the_tally() {
        let mut c = acting(vec![job_of(SEND, "a", "spira/a", "t1")]);
        c.walk.repos_left = vec!["x".into()];
        c.tally.sent = 4;
        let kept = persisted(&c);
        assert_eq!((kept.walk, kept.tally), (Walk::default(), Tally::default()));
        assert_eq!((kept.jobs, kept.pass), (c.jobs, c.pass));
    }

    #[test_id(tjntvsu)]
    #[test]
    fn a_store_that_did_not_answer_is_named_with_its_repository() {
        let said = store_failure("r", "down");
        assert!(said.contains("r:") && said.contains("down"), "{said}");
    }
}
