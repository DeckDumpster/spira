//! # batcher.forge — contract
//!
//! Unit `spira-rounds-forge-prod` (`batcher rounds-forge`, every 30 s, `TimeoutStartSec=3600`), pattern P2,
//! from [[scheduler-consolidation-2026-11-03]] §1 A. Paths are relative to `spira-releases/current`. It shares
//! the cut, the pure core and the round VM corpus with [[batcher-local]]; this page lists only what differs.
//!
//! **Code vs catalogue.** (1) The pass is per `land == queue` repo: *settle, then cut* (`batcher-cut/src/main.rs:1183-1189`).
//! Settle forks `queue verdict <repo>` and waits on CI (`main.rs:1256-1264`) — the same machine as [[queue-step]],
//! so this task must hand off to it, not run it. (2) The forge child is `forge pr-arm-queue` (`io.rs:1501-1515`);
//! the PR itself is opened by `queue batch open` (`io.rs:577-580`).
//!
//! ## Tick
//!
//! - Cadence 30 s, single-flight per queue repo; repos run independently (today they run in series, `main.rs:1217`).
//! - Admitted only while `SPIRA_BATCHER_FORGE_ENABLE != 0` (`main.rs:1299`, `:1204`). No pacing:
//!   pacing applies to queue.local only (`main.rs:1327`).
//! - Wakes (`WAKES`): `work.submitted`, `queue.step.cut_wanted` from [[queue-step]].
//!   No wake follows a gate's certifies-nothing mark: the next tick reads it.
//!
//! ## Observe
//!
//! Probe `batcher.forge.observe` (deadline 10 s), per repo:
//!
//! - **LcClient (S7a):** the same pool reads as [[batcher-local]] (`io.rs:212`, `:221`, `:244`, `:372-377`, `:495`, `:928`):
//!   every CERTIFIED row, and a SUBMITTED one whose reason says its gate certifies nothing
//!   (`lifecycle::bead::certifies_nothing`), kept SUBMITTED, so provisional. Every row the read
//!   leaves out comes with its cause.
//! - **Batch projection (S7b):** the open batch PR and members, read in-process from the store's watched projection (`io::read_open_batch`), no `queue batch show`.
//!   An open batch means *no cut* (`main.rs:285-288`).
//! - **Config (S10):** registry `land/root/landref/forge` (`main.rs:142-167`), `SPIRA_LOOM_ADDR` (`main.rs:1132`).
//! - Git edge reads: branch tips (`io.rs:394`), `confirm_base` and `foreign_beads` (`io.rs:625-692`).
//! - Carried, not observed: base-moved, conflict streaks.
//!
//! ## Decide
//!
//! Same pure core as [[batcher-local]] (`batcher/src/core.rs:44-717`, `drive.rs:296`) minus pacing, plus
//! `pr_record` / `opened_event` (`batcher/src/core.rs`). Carry: per repo machine state,
//! base-moved, conflict streaks. Fixtures: as [[batcher-local]], plus `main.rs` `drive_pass`/`plan` tests.
//!
//! **States:** `Idle`, `Disabled`, `Settling`, `Assembling`, `Opening`, `Open`.
//!
//! | State | Event | → State |
//! |---|---|---|
//! | Idle | observe: forge disabled | Disabled |
//! | Disabled | observe: enabled | Idle |
//! | Assembling | observe: assemble not in flight | Idle |
//! | Opening | observe: batch_open not in flight | Idle |
//! | Idle | observe: open batch PR | Settling (hand-off: emit `batch.settle_wanted` to [[queue-step]]; `arm`) |
//! | Settling | `batch.settled` | Idle |
//! | Idle | observe: no batch, `should_cut` = None | Idle (silent) |
//! | Idle | observe: trigger | Assembling (`fetch`, `assemble`) |
//! | Assembling | merged empty / held key | Idle |
//! | Assembling | merged | Opening |
//! | Opening | moved members (`main.rs:1032`) or foreign commits (`main.rs:1126`) | Idle (verdict red) |
//! | Opening | `batch_open` ok | Open (verdict green, metric) |
//! | Opening | observe: open batch with a PR, holding the round's members | Open (adopted: no second `batch_open`) |
//! | Opening | `batch_open` answers pending, or observe: that batch with no PR yet | Opening (`batch sweep` gives it a PR or releases it) |
//! | Assembling / Opening | `assemble` / `batch_open` lost at restart | unchanged (the same leg is asked again) |
//! | Open | `batch.settled` | Idle |
//!
//! `shots` is requested on `batch_open`'s answer, for the PR just opened, also when `observe` adopted
//! that PR first; its outcome moves no state. An adoption with no such answer asks for no shots.
//! Adopting writes no verdict or round metric, and leaves an unarmed auto-merge to the reconciler.
//!
//! Illegal: a second `batch_open` while the projection shows one open is refused naming `Open`.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `batcher.forge.observe` | store | 10 s | tick | — |
//! | `batcher.forge.note_left_out` | store | 60 s | repo + the left-out set | a note already left for that bead, cause and tip |
//! | `batcher.forge.arm` | forge | 60 s (bounded, unverified) | repo | — (`io.rs:1501`) |
//! | `batcher.forge.fetch` / `.assemble` | git | 60 s / 120 s | repo + round_key | lock held (`main.rs:261-264`) |
//! | `batcher.forge.withdraw` | store | 30 s | bead + version | not CERTIFIED (`io.rs:1178-1194`, `:851`) |
//! | `batcher.forge.shots` | container | 1500 s (`io.rs:1477-1478`) | repo + base + head | — best effort; comments the section on the PR |
//! | `batcher.forge.batch_open` | forge | 120 s (unverified) | repo + head | moved member, foreign commits, batch already open (`io.rs:577-586`); runs no capture |
//! | `batcher.forge.file` (judgement / incident) | store | 30 s | judgement ref | duplicate (`io.rs:2129`, `main.rs:461`) |
//! | `batcher.forge.verdict_write` | store | 5 s | repo + at | — (`io.rs:1434`) |
//!
//! `batch.settle_wanted` is an Emit, not an effect: settlement belongs to [[queue-step]].
//!
//! ## Silence
//!
//! Idle tick with the left-out set unchanged, an open batch already being settled, or a disabled repo: the
//! probe only.
//!
//! ## Replaces
//!
//! `spira-rounds-forge-prod.{service,timer}`; children `queue verdict <repo>` (`main.rs:1258`),
//! `forge pr-arm-queue` (`io.rs:1503`), `queue batch show|open` (`io.rs:553`, `:580`), `timeout 1500 testenv shots`
//! (`io.rs:1477`), `systemd-run … round-vm run` (`vm.rs:381`), `timeout spira-lc` (`io.rs:197`), `bash lib.sh bead_reopen`
//! (`io.rs:1189`, `:149`), `bead.sh file` (`io.rs:2146`), `tsd-write` (`io.rs:2110`).
//! Keys pinned: those of [[batcher-local]]'s `env_for` (`main.rs:187-223`) plus `SPIRA_BATCHER_FORGE_ENABLE`
//! (`main.rs:1299`) and `SPIRA_LOOM_ADDR` (`main.rs:1132`).
//!
//! ## Reverse
//!
//! Release rollback restores the unit; `Observe` mode (S4) shadows every effect; `SPIRA_BATCHER_FORGE_ENABLE=0`
//! remains the operator hold in both.
//!

use std::collections::{BTreeMap, BTreeSet};

use batcher::core;
use runtime::event::*;
use runtime::units::UnitRan;
use serde::{Deserialize, Serialize};

use crate::batcher_local::{
    digest, flying_by_repo, handle_p2, interests, left_out_note, select_split, table_step,
    Assembled, Leg, On, Policy, P2,
};
use task_kernel::shape::{self as kit, Act, Shape};

pub use crate::batcher_local::Member;

pub const NAME: &str = "batcher.forge";
pub const STREAM: &str = task_kernel::shape::BATCHER_FORGE_STREAM;
pub const TICK: EventKindTag = "batcher.forge.tick";
pub const STATE: EventKindTag = "batcher.forge.state";
/// The hand-off of an open batch PR's settlement to `queue.step`: an Emit.
pub const SETTLE_WANTED: EventKindTag = task_kernel::shape::SETTLE_WANTED;
/// `queue.step`'s answer: the batch settled. Read here as the batch projection no longer
/// showing the batch open, since an Emit lands on its emitter's stream, not this one.
pub const SETTLED: EventKindTag = "batch.settled";
pub const OBSERVE: &str = "batcher.forge.observe";
pub const ARM: &str = "batcher.forge.arm";
pub const FETCH: &str = "batcher.forge.fetch";
pub const ASSEMBLE: &str = "batcher.forge.assemble";
pub const WITHDRAW: &str = "batcher.forge.withdraw";
pub const SHOTS: &str = "batcher.forge.shots";
pub const BATCH_OPEN: &str = "batcher.forge.batch_open";
pub const FILE: &str = "batcher.forge.file";
pub const VERDICT_WRITE: &str = "batcher.forge.verdict_write";
pub const NOTE_LEFT_OUT: &str = "batcher.forge.note_left_out";

pub const CADENCE_MS: u64 = 30_000;
pub const OBSERVE_DEADLINE_MS: u64 = 10_000;

pub const ACTS: &[(&str, u64)] = &[
    (ARM, 60_000),
    (FETCH, 60_000),
    (ASSEMBLE, 120_000),
    (WITHDRAW, 30_000),
    (SHOTS, 1_500_000),
    (BATCH_OPEN, 120_000),
    (FILE, 30_000),
    (VERDICT_WRITE, 5_000),
    (NOTE_LEFT_OUT, 60_000),
];
pub const EMITS: &[EventKindTag] = &[SETTLE_WANTED];
/// Hand-offs that wake it at once, besides its tick: a submission sifted, a batch settled.
pub const WAKES: &[EventKindTag] = &[kit::WORK_SUBMITTED, task_kernel::shape::CUT_WANTED];
pub const EFFECTS: &[&str] = &[
    runtime::units::UNIT_FACTS,
    OBSERVE,
    ARM,
    FETCH,
    ASSEMBLE,
    WITHDRAW,
    SHOTS,
    BATCH_OPEN,
    FILE,
    VERDICT_WRITE,
    NOTE_LEFT_OUT,
];
pub const KEYS: &[&str] = &[
    "SPIRA_RUN",
    "SPIRA_DB",
    "SPIRA_QUEUE_DIR",
    "SPIRA_FORGE",
    "SPIRA_HYPERVISOR_MEM_MIB",
    "SPIRA_ROUND_VM_MEM_MIB",
    "SPIRA_CI_RUNNER_MEM_MIB",
    "SPIRA_BATCH_MAXPAR",
    "SPIRA_BATCHER_WALL_SECS",
    "SPIRA_BATCHER_STALL_SECS",
    "SPIRA_BATCHER_MEND_DEADLINE_SECS",
    "SPIRA_GIT_NAME",
    "SPIRA_GIT_EMAIL",
    "SPIRA_LC_TIMEOUT",
    "SPIRA_BATCHER_ORPHAN_REDRIVE_SECS",
    "SPIRA_BATCHER_PAUSE_LIFT_SECS",
    "SPIRA_BATCHER_ROUND_SLACK_SECS",
    "SPIRA_BATCHER_FORGE_ENABLE",
    "SPIRA_LOOM_ADDR",
];
pub const UNREGISTERED: &[&str] = &[
    "SPIRA_BATCHER_ROUND_SLOTS",
    "SPIRA_BATCHER_POLL_SECS",
    "SPIRA_VERDICTS",
    "ROUND_CPU_QUOTA",
];

pub const SHAPE: Shape = Shape {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    observe: OBSERVE,
    observe_deadline_ms: OBSERVE_DEADLINE_MS,
};

/// The batch projection's open batch PR.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub pr: u64,
    pub head: String,
    pub members: Vec<String>,
}

/// One admitted `queue` repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub pool: Vec<Member>,
    pub blockers: Vec<String>,
    pub basefail: Vec<String>,
    pub open_batch: Option<Batch>,
    pub branch_tips: BTreeMap<String, String>,
    pub base_sha: String,
    /// `confirm_base` agreed the base is what the cut was assembled on.
    pub base_confirmed: bool,
    /// Commits on the assembled head that belong to no member (`foreign_beads`).
    pub foreign: Vec<String>,
    /// Beads the pool read kept out of the pool, with why.
    #[serde(default)]
    pub left_out: Vec<batcher_cut::io::LeftOut>,
    /// Blockers whose standing in-force condition is due to be cleared.
    #[serde(default)]
    pub conditions_over: Vec<String>,
    /// The effects of this task asked for this repo and not yet answered, as the scheduler holds
    /// them; `None` when the handler could not say.
    #[serde(default)]
    pub in_flight: Option<Vec<String>>,
}

/// One repository as the probe read it. The pool's tips are the sifted ones: a forge cut asks no sift.
pub fn observed_repo(
    certified: Vec<core::Member>,
    left_out: Vec<batcher_cut::io::LeftOut>,
    open_batch: Option<Batch>,
    base_sha: String,
) -> Repo {
    let pool: Vec<Member> = certified
        .into_iter()
        .map(|m| {
            let tip = m.tip.clone();
            Member::read(m, Some(tip))
        })
        .collect();
    let blockers = pool.iter().flat_map(|m| m.deps.clone()).collect();
    let branch_tips = pool.iter().map(|m| (m.id.clone(), m.tip.clone())).collect();
    Repo {
        pool,
        blockers,
        open_batch,
        branch_tips,
        base_sha,
        base_confirmed: true,
        left_out,
        ..Repo::default()
    }
}

impl Repo {
    /// The pool as [`crate::batcher_local`]'s cut reads it.
    fn local(&self) -> crate::batcher_local::Repo {
        crate::batcher_local::Repo {
            pool: self.pool.clone(),
            blockers: self.blockers.clone(),
            basefail: self.basefail.clone(),
            branch_tips: self.branch_tips.clone(),
            base_sha: self.base_sha.clone(),
            left_out: self.left_out.clone(),
            conditions_over: self.conditions_over.clone(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// `SPIRA_BATCHER_FORGE_ENABLE` as pinned.
    pub enabled: bool,
    pub repos: BTreeMap<String, Repo>,
    pub now_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum State {
    #[default]
    #[serde(alias = "Corpus", alias = "Attributing")]
    Idle,
    Disabled,
    Settling,
    Assembling,
    Opening,
    Open,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    ForgeDisabled,
    ForgeEnabled,
    /// The effect the state waits on is not in flight: no outcome will come.
    EffectUnsent,
    OpenBatch,
    BatchSettled,
    NoTrigger,
    Cut,
    MergedEmpty,
    Merged,
    MovedOrForeign,
    BatchOpened,
    /// A second `batch_open` while the projection shows one open.
    BatchOpen,
}

pub static TABLE: &[(State, Trigger, State)] = &[
    (State::Idle, Trigger::ForgeDisabled, State::Disabled),
    (State::Disabled, Trigger::ForgeDisabled, State::Disabled),
    (State::Disabled, Trigger::ForgeEnabled, State::Idle),
    (State::Assembling, Trigger::EffectUnsent, State::Idle),
    (State::Opening, Trigger::EffectUnsent, State::Idle),
    (State::Idle, Trigger::OpenBatch, State::Settling),
    (State::Settling, Trigger::BatchSettled, State::Idle),
    (State::Idle, Trigger::NoTrigger, State::Idle),
    (State::Idle, Trigger::Cut, State::Assembling),
    (State::Assembling, Trigger::MergedEmpty, State::Idle),
    (State::Assembling, Trigger::Merged, State::Opening),
    (State::Opening, Trigger::MovedOrForeign, State::Idle),
    (State::Opening, Trigger::BatchOpened, State::Open),
    (State::Open, Trigger::BatchSettled, State::Idle),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCarry {
    pub state: State,
    pub round_key: Option<String>,
    pub base_moved: Option<(String, u64)>,
    pub conflict_streaks: BTreeMap<String, u32>,
    /// Round keys whose cut assembled nothing: not re-cut until the pool changes.
    #[serde(default)]
    pub held_keys: Vec<String>,
    /// Pool members refused for an unlanded prerequisite, with the first one, as of the last pass.
    #[serde(default)]
    pub blocked: BTreeMap<String, String>,
    #[serde(default)]
    pub members: Vec<(String, String)>,
    #[serde(default)]
    pub wt: String,
    #[serde(default)]
    pub base: String,
    /// The (id, cause tag, tip) of each bead the last note effect named as left out of the cut.
    #[serde(default)]
    pub left_noted: Vec<(String, String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub repos: BTreeMap<String, RepoCarry>,
}

/// What `batch_open` answers: the PR it opened, and the round head it opened it at.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opened {
    #[serde(default)]
    pub pr: String,
    #[serde(default)]
    pub head: String,
    /// The round's batch is recorded and has no PR yet: neither opened nor refused.
    #[serde(default)]
    pub pending: bool,
}

pub fn step(state: State, event: Trigger) -> Result<State, String> {
    table_step(NAME, TABLE, state, event)
}

struct Machine<'a> {
    repo: &'a str,
    rc: RepoCarry,
    acts: Vec<Act>,
    now_ms: u64,
}

impl Machine<'_> {
    fn go(&mut self, on: Trigger) -> bool {
        step(self.rc.state, on).map(|to| self.rc.state = to).is_ok()
    }

    fn leg(&self) -> Leg {
        Leg {
            members: self.rc.members.clone(),
            wt: self.rc.wt.clone(),
            base: self.rc.base.clone(),
            round_key: self.rc.round_key.clone().unwrap_or_default(),
            ..Leg::on(self.repo)
        }
    }

    fn open(&mut self) {
        let key = format!(
            "{}:{}",
            self.repo,
            digest(self.rc.round_key.as_deref().unwrap_or_default())
        );
        self.acts.push(Leg { key, ..self.leg() }.act(BATCH_OPEN));
    }

    /// Best effort: nothing waits on the capture, and its outcome moves no state.
    fn shots(&mut self, opened: Opened) {
        let key = format!("{}:{}:{}", self.repo, self.rc.base, opened.head);
        self.acts.push(
            Leg {
                key,
                head: opened.head,
                pr: opened.pr,
                ..self.leg()
            }
            .act(SHOTS),
        );
    }

    fn verdict(&mut self, verdict: &str, why: &str) {
        self.acts.push(
            Leg {
                key: format!("{}:{}", self.repo, self.now_ms),
                bead: verdict.into(),
                why: why.into(),
                ..Leg::on(self.repo)
            }
            .act(VERDICT_WRITE),
        );
    }

    /// Back to Idle with the round forgotten.
    fn reset(&mut self) {
        let kept = std::mem::take(&mut self.rc);
        self.rc = RepoCarry {
            state: kept.state,
            base_moved: kept.base_moved,
            conflict_streaks: kept.conflict_streaks,
            held_keys: kept.held_keys,
            left_noted: kept.left_noted,
            ..RepoCarry::default()
        };
    }

    /// The open batch holding this round's members; its `pr` is 0 until it has one.
    fn recorded<'r>(&self, repo: &'r Repo) -> Option<&'r Batch> {
        repo.open_batch
            .as_ref()
            .filter(|b| same_members(&self.rc.members, b.members.iter().map(String::as_str)))
    }

    /// The effect the state waits on, when the scheduler says it holds none in flight for the repo.
    fn unsent(&self, repo: &Repo) -> Option<&'static str> {
        let effect = match self.rc.state {
            State::Assembling => ASSEMBLE,
            State::Opening if self.recorded(repo).is_none_or(|b| b.pr != 0) => BATCH_OPEN,
            _ => return None,
        };
        repo.in_flight
            .as_ref()
            .filter(|f| !f.iter().any(|e| e == effect))
            .map(|_| effect)
    }

    fn observe(&mut self, policy: &Policy, enabled: bool, repo: &Repo) {
        // Ahead of `unsent`: a PR opened just before a restart is adopted, not cut again.
        // A record with no PR is an open cut short, not one to adopt.
        if self.rc.state == State::Opening && self.recorded(repo).is_some_and(|b| b.pr != 0) {
            self.go(Trigger::BatchOpened);
        }
        // Ahead of the disabled gate: a forgotten round must not be cut again under the hold.
        if let Some(effect) = self.unsent(repo) {
            eprintln!("{NAME} {}: forgetting its {:?} round {:?}: its {effect} was never answered and none is in flight", self.repo, self.rc.state, self.rc.round_key);
            self.go(Trigger::EffectUnsent);
            self.reset();
        }
        if !enabled && matches!(self.rc.state, State::Idle | State::Disabled) {
            self.go(Trigger::ForgeDisabled);
            return;
        }
        if self.rc.state == State::Disabled {
            self.go(Trigger::ForgeEnabled);
        }
        match self.rc.state {
            State::Idle => self.idle(policy, repo),
            State::Settling | State::Open if repo.open_batch.is_none() => {
                self.go(Trigger::BatchSettled);
                self.reset();
            }
            _ => {}
        }
    }

    fn idle(&mut self, policy: &Policy, repo: &Repo) {
        // `main.rs:285-288`: an open batch means no cut; its settlement is queue.step's.
        if let Some(b) = &repo.open_batch {
            self.go(Trigger::OpenBatch);
            let input =
                serde_json::json!({ "repo": self.repo, "pr": b.pr, "head": b.head }).to_string();
            self.acts
                .push(Act::new(SETTLE_WANTED, format!("{}:{}", self.repo, b.pr)).with_input(input));
            self.acts.push(
                Leg {
                    key: self.repo.to_string(),
                    ..Leg::on(self.repo)
                }
                .act(ARM),
            );
            return;
        }
        let (selected, selection_out) = select_split(&repo.local(), policy.max_members);
        let held = match &selected {
            Ok((pool, key)) if self.rc.held_keys.contains(key) => pool
                .iter()
                .map(|m| batcher_cut::io::LeftOut {
                    id: m.id.clone(),
                    tip: m.tip.clone(),
                    cause: batcher_cut::io::Cause::RoundHeld { key: key.clone() },
                })
                .collect(),
            _ => vec![],
        };
        let left = repo
            .left_out
            .iter()
            .cloned()
            .chain(selection_out)
            .chain(held)
            .collect();
        self.acts.extend(
            left_out_note(
                self.repo,
                &mut self.rc.left_noted,
                left,
                &repo.conditions_over,
            )
            .map(|leg| leg.act(NOTE_LEFT_OUT)),
        );
        match selected {
            Ok((pool, key)) if !self.rc.held_keys.contains(&key) => {
                self.go(Trigger::Cut);
                self.rc.round_key = Some(key.clone());
                let members: Vec<(String, String)> =
                    pool.iter().map(|m| (m.id.clone(), m.tip.clone())).collect();
                let versions = repo
                    .pool
                    .iter()
                    .filter(|m| members.iter().any(|(id, _)| id == &m.id))
                    .map(|m| (m.id.clone(), m.version))
                    .collect();
                self.acts.push(
                    Leg {
                        key: format!("{}:{}", self.repo, repo.base_sha),
                        base: repo.base_sha.clone(),
                        ..Leg::on(self.repo)
                    }
                    .act(FETCH),
                );
                self.acts.push(
                    Leg {
                        key: format!("{}:{}", self.repo, digest(&key)),
                        members,
                        versions,
                        round_key: key,
                        base: repo.base_sha.clone(),
                        ..Leg::on(self.repo)
                    }
                    .act(ASSEMBLE),
                );
            }
            _ => {
                self.go(Trigger::NoTrigger);
            }
        }
    }

    fn outcome(&mut self, effect: &str, ok: bool, body: &str, leg: &Leg) {
        let lost = !ok && body == runtime::engine::LOST_AT_RESTART;
        match (self.rc.state, effect) {
            (State::Assembling, ASSEMBLE) | (State::Opening, BATCH_OPEN) if lost => {
                self.acts.push(leg.clone().act(effect))
            }
            // Whether it ran is unknown, so it is no refusal: a leg's end is read through `unit.facts`.
            _ if lost => {}
            (State::Assembling, ASSEMBLE) => {
                let a: Assembled = if ok {
                    serde_json::from_str(body).unwrap_or_default()
                } else {
                    Assembled::default()
                };
                self.assembled(a, leg, ok);
            }
            (State::Opening, BATCH_OPEN) => {
                let o: Opened = if ok {
                    serde_json::from_str(body).unwrap_or_default()
                } else {
                    Opened::default()
                };
                if o.pending {
                    // `observe` waits on the record.
                } else if o.pr.is_empty() {
                    self.go(Trigger::MovedOrForeign);
                    self.verdict("red", body.trim());
                    self.reset();
                } else {
                    self.go(Trigger::BatchOpened);
                    self.shots(o);
                }
            }
            // `observe` adopted the PR before this answer came: its shots are still to ask for.
            (State::Open, BATCH_OPEN) if ok => {
                let o: Opened = serde_json::from_str(body).unwrap_or_default();
                if !o.pr.is_empty() {
                    self.shots(o);
                }
            }
            _ => {}
        }
    }

    fn assembled(&mut self, a: Assembled, leg: &Leg, ok: bool) {
        if !a.base.is_empty() && self.rc.base_moved.as_ref().map(|b| &b.0) != Some(&a.base) {
            self.rc.base_moved = Some((a.base.clone(), self.now_ms));
        }
        for (id, _) in &a.conflicts {
            let n = self.rc.conflict_streaks.get(id).copied().unwrap_or(0) + 1;
            if n >= crate::batcher_local::CONFLICT_EJECT_ROUNDS {
                self.rc.conflict_streaks.remove(id);
                let version = leg.versions.get(id).copied().unwrap_or_default();
                self.acts.push(
                    Leg {
                        bead: id.clone(),
                        key: format!("{id}:{version}"),
                        why: format!("conflicted with the round {n} cuts running"),
                        conflict: a.details.get(id).cloned().unwrap_or_default(),
                        versions: [(id.clone(), version)].into(),
                        ..Leg::on(self.repo)
                    }
                    .act(WITHDRAW),
                );
            } else {
                self.rc.conflict_streaks.insert(id.clone(), n);
            }
        }
        let key = core::round_key(&a.merged);
        if a.merged.is_empty() || self.rc.held_keys.contains(&key) {
            if ok && !self.rc.held_keys.contains(&leg.round_key) {
                self.rc.held_keys.push(leg.round_key.clone());
                let over = self
                    .rc
                    .held_keys
                    .len()
                    .saturating_sub(crate::batcher_local::HELD_KEYS);
                self.rc.held_keys.drain(..over);
            }
            self.go(Trigger::MergedEmpty);
            self.reset();
            return;
        }
        self.rc.round_key = Some(key);
        self.rc.members = a.merged;
        self.rc.wt = a.wt;
        self.rc.base = a.base;
        self.go(Trigger::Merged);
        self.open();
    }
}

/// Whether a batch holding the ids `held` is the round of `members`.
fn same_members<'a>(members: &'a [(String, String)], held: impl Iterator<Item = &'a str>) -> bool {
    !members.is_empty()
        && members
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<BTreeSet<_>>()
            == held.collect()
}

fn store(carry: &mut Carry, repo: &str, rc: RepoCarry) {
    if rc == RepoCarry::default() {
        carry.repos.remove(repo);
    } else {
        carry.repos.insert(repo.to_string(), rc);
    }
}

pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    decide_with(&Policy::default(), carry, snap)
}

/// `decide` with the pinned policy.
pub fn decide_with(policy: &Policy, carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    let (mut next, mut acts) = (carry.clone(), vec![]);
    for (name, repo) in &snap.repos {
        let mut m = Machine {
            repo: name,
            rc: carry.repos.get(name).cloned().unwrap_or_default(),
            acts: vec![],
            now_ms: snap.now_ms,
        };
        m.observe(policy, snap.enabled, repo);
        m.rc.blocked = crate::batcher_local::blocked_of(&repo.local());
        store(&mut next, name, m.rc);
        acts.extend(m.acts);
    }
    (next, acts)
}

pub fn on_outcome(
    carry: &Carry,
    effect: &str,
    ok: bool,
    body: &str,
    leg: &Leg,
    now_ms: u64,
) -> (Carry, Vec<Act>) {
    let mut next = carry.clone();
    if effect == NOTE_LEFT_OUT {
        if !ok {
            next.repos
                .entry(leg.repo.clone())
                .or_default()
                .left_noted
                .clear();
        }
        return (next, vec![]);
    }
    let mut m = Machine {
        repo: &leg.repo,
        rc: carry.repos.get(&leg.repo).cloned().unwrap_or_default(),
        acts: vec![],
        now_ms,
    };
    m.outcome(effect, ok, body, leg);
    let acts = m.acts;
    store(&mut next, &leg.repo, m.rc);
    (next, acts)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatcherForge {
    pub pinned: BTreeMap<String, String>,
    pub policy: Policy,
    interests: Vec<EventKindTag>,
}

impl BatcherForge {
    pub fn new(pinned: BTreeMap<String, String>) -> Self {
        BatcherForge {
            policy: Policy::pinned(&pinned),
            pinned,
            interests: interests(TICK, WAKES),
        }
    }

    pub fn from_settings(settings: &impl task_kernel::Settings) -> Self {
        Self::new(kit::pin(settings, NAME, KEYS))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, kit::Retrying::new(self, &SHAPE, CADENCE_MS))
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("batcher.forge/boot", STREAM, EventKind::new(TICK, ""))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Map {
    name: "repos",
    drop: &[],
}];

impl Handler for BatcherForge {
    fn interests(&self) -> &[EventKindTag] {
        &self.interests
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let observed = |carry: &Carry, body: &str| {
            serde_json::from_str::<Snapshot>(body).ok().map(|mut snap| {
                in_flight(view, &ev.stream, &mut snap);
                decide_with(&self.policy, carry, &snap)
            })
        };
        let outcome = |carry: &Carry, effect: &str, ok: bool, body: &str, input: &str| {
            match serde_json::from_str::<Leg>(input) {
                Ok(leg) => on_outcome(carry, effect, ok, body, &leg, ev.at),
                Err(_) => (carry.clone(), vec![]),
            }
        };
        // `handle_p2` takes both: the forge batcher starts no leg, so none ends and none is read.
        let ran = |_: &Carry, _: &UnitRan| None;
        let legs = |_: &Carry| Vec::new();
        handle_p2(
            &P2 {
                shape: &SHAPE,
                acts: ACTS,
                emits: EMITS,
                effects: EFFECTS,
                wakes: WAKES,
            },
            view,
            ev,
            On {
                observed,
                outcome,
                ran,
                legs,
                due: |_: &Carry, _| None,
            },
        )
    }
}

/// Each repo of `snap` given the effects of this task the stream has asked for and not had answered.
fn in_flight(view: &Projection, stream: &StreamKey, snap: &mut Snapshot) {
    let mut flying = flying_by_repo(view, stream, |input| {
        serde_json::from_str::<Leg>(input).ok().map(|leg| leg.repo)
    });
    for (name, repo) in &mut snap.repos {
        repo.in_flight = Some(flying.remove(name).unwrap_or_default());
    }
}

/// The runners. The cut, the corpus and the withdrawals are [`crate::batcher_local`]'s seam; the
/// forge's own are the queue's arming, the shots and the PR.
pub mod edge {
    use batcher_cut::io;

    use crate::batcher_local::{
        edge::{env, leg},
        Leg,
    };
    use super::{Batch, Opened, Repo, Snapshot};
    use crate::Host;
    use runtime::EffectSpec;

    fn json<T: serde::Serialize>(v: &T) -> Result<String, String> {
        serde_json::to_string(v).map_err(|e| e.to_string())
    }

    /// One repo's pool read, as the probe puts it in the snapshot.
    pub fn pool_snapshot(env: &io::Env, repo: &io::Repo) -> Result<Repo, String> {
        let (certified, left_out) = io::certified_pool_left_out(env, repo)?;
        Ok(Repo {
            conditions_over: io::conditions_over(env, repo),
            ..super::observed_repo(certified, left_out, None, io::resolve_base_sha(repo)?)
        })
    }

    /// The probe: every `queue` repo's certified pool and open batch PR.
    pub fn observe(_: &impl Host, _: &str, _: &EffectSpec) -> Result<String, String> {
        let env = env()?;
        io::lc_forget(&env);
        let reg = io::registry(&env);
        let enabled = spira_config::process::cfg("SPIRA_BATCHER_FORGE_ENABLE")?.trim() != "0";
        let mut snap = Snapshot {
            enabled,
            now_ms: spira_config::vtime::now_epoch() * 1000,
            ..Snapshot::default()
        };
        for name in reg.names().into_iter().filter(|n| reg.land(n) == "queue") {
            let repo = batcher_cut::find_repo(&env, &name)?;
            let read = pool_snapshot(&env, &repo)?;
            let open_batch = io::read_open_batch(&env, &name)?.map(|b| Batch {
                pr: b.pr.trim_start_matches('#').parse().unwrap_or_default(),
                head: String::new(),
                members: b.members.into_iter().map(|(id, _)| id).collect(),
            });
            snap.repos.insert(name, Repo { open_batch, ..read });
        }
        json(&snap)
    }

    pub fn note_left_out(e: &impl Host, k: &str, spec: &EffectSpec) -> Result<String, String> {
        crate::batcher_local::edge::note_left_out(e, k, spec)
    }

    /// `forge pr-arm-queue`: the repo's merge queue is armed before a batch settles.
    pub fn arm(_: &impl Host, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        io::forge_arm_queue(&batcher_cut::find_repo(&env, &leg.repo)?)?;
        Ok("{}".into())
    }

    pub fn fetch(e: &impl Host, k: &str, spec: &EffectSpec) -> Result<String, String> {
        crate::batcher_local::edge::fetch(e, k, spec)
    }

    pub fn assemble(e: &impl Host, k: &str, spec: &EffectSpec) -> Result<String, String> {
        crate::batcher_local::edge::assemble(e, k, spec)
    }

    pub fn withdraw(e: &impl Host, k: &str, spec: &EffectSpec) -> Result<String, String> {
        crate::batcher_local::edge::withdraw(e, k, spec)
    }

    /// `testenv shots` for the opened PR's head, posted on the PR as a comment; best effort.
    pub fn shots(_: &impl Host, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let loom = spira_config::process::cfg("SPIRA_LOOM_ADDR").ok();
        post_shots(
            &env,
            &batcher_cut::find_repo(&env, &leg.repo)?,
            &leg,
            loom.as_deref(),
        )
    }

    /// [`shots`] on a resolved repo.
    pub fn post_shots(
        env: &io::Env,
        repo: &io::Repo,
        leg: &Leg,
        loom: Option<&str>,
    ) -> Result<String, String> {
        let section = io::batch_shots_section(
            &env.testenv_bin,
            &env.run,
            loom,
            &repo.name,
            &leg.base,
            &leg.head,
        );
        if !section.is_empty() {
            io::forge_pr_comment(repo, &leg.pr, &section)?;
        }
        Ok(section)
    }

    /// The PR of the open batch that holds exactly `members`, once it has one.
    pub fn already_open(
        open: Option<&io::OpenBatch>,
        members: &[(String, String)],
    ) -> Option<String> {
        open.filter(|o| !o.pr.is_empty() && holds(members, o))
            .map(|o| o.pr.trim_start_matches('#').to_string())
    }

    fn holds(members: &[(String, String)], open: &io::OpenBatch) -> bool {
        super::same_members(members, open.members.iter().map(|(id, _)| id.as_str()))
    }

    /// The batch PR (`open_round_pr`), or the one already open for these members, since an open
    /// asked again after a restart may have succeeded; pending while their batch has no PR yet.
    /// Refused when a member moved since the round was built or the head carries a non-member's
    /// commits.
    pub fn batch_open(_: &impl Host, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let repo = batcher_cut::find_repo(&env, &leg.repo)?;
        json(&open_or_adopt(
            &env,
            &repo,
            &leg,
            io::read_open_batch(&env, &leg.repo)?.as_ref(),
        )?)
    }

    /// [`batch_open`] on a resolved repo whose open batch is `open`.
    pub fn open_or_adopt(
        env: &io::Env,
        repo: &io::Repo,
        leg: &Leg,
        open: Option<&io::OpenBatch>,
    ) -> Result<Opened, String> {
        if let Some(pr) = already_open(open, &leg.members) {
            return Ok(Opened {
                pr,
                head: io::head_of(std::path::Path::new(&leg.wt))?,
                ..Opened::default()
            });
        }
        if open.is_some_and(|o| o.pr.is_empty() && holds(&leg.members, o)) {
            return Ok(Opened {
                pending: true,
                ..Opened::default()
            });
        }
        open_pr(env, repo, leg)
    }

    /// [`batch_open`] on a resolved repo, with no batch open for it yet.
    pub fn open_pr(env: &io::Env, repo: &io::Repo, leg: &Leg) -> Result<Opened, String> {
        let members: Vec<batcher::core::Member> = leg
            .members
            .iter()
            .map(|(id, tip)| batcher::core::Member {
                id: id.clone(),
                tip: tip.clone(),
                title: String::new(),
                priority: None,
                express: false,
                base_fix: false,
                certified_at: 0,
                stack: Default::default(),
                blocked_by: vec![],
                provisional: false,
                entangled: vec![],
            })
            .collect();
        let moved = io::moved_members(repo, &leg.base, &members);
        if !moved.is_empty() {
            return Err(format!("refused to open — {} changed since the round was built (new patches); rebuild and retest", moved.join(", ")));
        }
        let head = io::head_of(std::path::Path::new(&leg.wt))?;
        // No shots here: a capture outlives this effect's deadline; `shots` comments them later.
        let (pr, armed) = batcher_cut::open_round_pr(
            env,
            repo,
            &members,
            &head,
            "",
            spira_config::vtime::now_epoch(),
            None,
            None,
            None,
        )?;
        if let Err(e) = armed {
            eprintln!("batcher.forge {}: PR {pr} opened, auto-merge not armed ({e}) — the reconciler arms it", leg.repo);
        }
        Ok(Opened {
            pr,
            head,
            ..Opened::default()
        })
    }

    /// The judgement a twice-red round files against its members.
    pub fn file(_: &impl Host, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let repo = batcher_cut::find_repo(&env, &leg.repo)?;
        let j = batcher::core::Judgement {
            source: batcher::core::RedSource::Local,
            suites: vec![],
        };
        let ids: Vec<String> = leg.members.iter().map(|(id, _)| id.clone()).collect();
        io::file_judgement(&env, &repo, &j, &ids, &leg.why, None)
    }

    pub fn verdict_write(_: &impl Host, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        io::write_local_verdict(&env, &leg.repo, &leg.bead, &leg.why);
        Ok("{}".into())
    }
}
