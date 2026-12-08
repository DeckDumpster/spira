//! # queue.step — contract
//!
//! Replaces `spira-verdict-prod` (`queue step --all`). Pattern P2 of [[scheduler-consolidation-2026-11-03]].
//! Paths are relative to `spira-releases/current/queue/src/`. Today one pass is, per queue-mode repo
//! under its step lock, **verdict → cut → publish** (`ops/simple.rs:514-526`): `verdict::pass`
//! (`:517`), a forked `batcher cut` (`:518` → `ops/simple.rs:357`, `real.rs:938`), and for
//! `queue.local` an in-process `publish` (`:522`).
//!
//! **Code vs catalogue.** `gate.sh` and `release` are not reached from `step --all`: `gate.sh` is
//! `queue submit` only (`ops/simple.rs:63`), `release` is `land-local` (`ops/land.rs:187`). testenv
//! is not reached. The
//! real long legs are `batcher cut` and the verdict pass.
//!
//! ## Tick
//!
//! - No period. Woken by `forge.changed` of the check and pull-request kinds for its repository,
//!   by `batches/` and `lifecycle/` changes, and by `round.closed{repo}`. Its own clocks are the
//!   judgement cap and a harness fault's re-run spacing.
//! - One machine **per repo** in `queue`/`queue.local` mode (`ops/simple.rs:477`); single-flight per
//!   repo replaces the step lock (`lock.rs:210`, `ops/simple.rs:409`). A busy repo is skipped, not
//!   failed (`ops/simple.rs:491`).
//!
//! ## Observe
//!
//! `queue.step.observe{repo}` → `Snapshot{mode, lc_ok, open_batch?, publish_rec?, pr_state, check, base_sha, lock_skips, provisional_reds, batches_on_store}`:
//!
//! - repo list and per-repo settings: `Settings` (S10) replacing `Lib::repos` (`real.rs:614`) and the
//!   `bash lib.sh` `Op::Context` fork (`real.rs:515`, keys in `seam.rs:54-80`).
//! - `lc_ok`: LcClient `list --state IN_DELIVERY` (`real.rs:1882`), today `timeout spira-lc` (`real.rs:1482`).
//! - `open_batch`: the **batch projection (S7b)**, which `forge_batch::read` (`ops/forge_batch.rs:62`)
//!   answers today from the store's rounds door or the `queue/<repo>/batch` file.
//! - `publish_rec`: `queue/<repo>/publish` (`ops/verdict.rs:239`) — a file today; becomes a store record (unverified that S7 carries it).
//! - `publish_check`: forge `check-status` of the standing publish record's PR and branch.
//! - `pr_state`, `check`: forge `pr-state` / `check-status` (`real.rs:1367`, `:1376`; read at
//!   `ops/verdict.rs:264`, `:226`, `:1080`, `:1099`). These are forge reads inside the probe (class `forge`).
//! - `base_sha`: `git rev-parse <landref>` (`ops/verdict.rs:1508`).
//! - `provisional_reds`: `round::gate_red_at` per provisional member (`ops/verdict.rs:827-862`).
//!
//! ## Decide
//!
//! `decide(carry, snap) -> (carry, Vec<Act>)`, pure. Carry: `{lock_skips, fault_retries, red_streak, alarmed_head}`
//! (today files `lock-skips`, `publish-fault-retries`, `publish-red-streak`, `publish-missing-workflow`;
//! `ops/verdict.rs:866`, `:316-317`, `:332`). Existing pure cores reused: `normalize_status` (`:124`),
//! `infra_red` (`:148`), `classify_pending` (`:978`), `classify_fault_rerun` (`:997`). Fixtures: the
//! `tests.rs` step cases (`tests.rs:1905-2143`) and the verdict fixtures in `tests.rs`.
//!
//! ### States (per repo)
//!
//! `Idle, Observing, Settling, Pushing, Landing, Judging, Cutting, Publishing, Waiting`
//!
//! | state | event | → state | act |
//! |---|---|---|---|
//! | Idle | `queue.step.tick` | Observing | `queue.step.observe` |
//! | Observing | snapshot, no batch, no publish rec | Cutting | `queue.step.cut_wanted` |
//! | Observing | check `pending` | Waiting | — |
//! | Observing | check `green`, head = sealed, base unmoved | Pushing | `queue.step.push` (ff) |
//! | Observing | check `green`, base moved | Settling | `queue.step.push` (rebased head, `:1692`) |
//! | Observing | check `red`, batcher-owned | Judging | `queue.step.judgement` (unit.start of `queue verdict <repo>`) |
//! | Observing | check `harness_fault` | Settling | `queue.step.rerun` or `queue.step.notify` |
//! | Observing | PR `closed`/`merged` | Settling | `queue.step.reconcile` (`ops/reconcile.rs:22`) |
//! | Observing | the flip rerun's check ([`Flip::VerdictPass`]) | Waiting | `queue.step.reconcile` (`queue verdict`), anew each tick |
//! | Observing | batcher-owned record with no PR, batches on the store | Waiting | `queue.step.sweep`, anew each tick |
//! | Pushing | `effect.succeeded` | Landing | `queue.step.land` |
//! | Pushing | `effect.failed` | Idle | `queue.step.notify` (ff refused, `:301-311`) |
//! | Pushing | `effect.timed_out`, lost at a restart | Pushing | `queue.step.push`, the same input |
//! | Landing | `effect.succeeded` | Cutting | `queue.step.close_bead`, `queue.step.cut_wanted` |
//! | Landing | `effect.timed_out`, lost at a restart | Landing | `queue.step.land`, the same input |
//! | Judging | `unit.ran{ok, id=}` | Cutting | `queue.step.record` (judgement id, `:2167`); the batch is not settled |
//! | Judging | `unit.ran{fail}` / deadline | Idle | `queue.step.notify`, once per batch; the next tick observes it again |
//! | Judging | `queue.step.judgement` lost at a restart | Judging | — (`unit.facts` or the cap ends the leg) |
//! | Settling | outcome of `reconcile`, `sweep` or `notify` | Cutting | — |
//! | Settling | outcome of `queue.step.rerun` | Idle | —; the batch is not settled |
//! | Cutting | emitted | Publishing (`queue.local`) / Idle | `queue.step.publish_wanted` |
//! | Publishing | emitted | Idle | — |
//! | Waiting | next tick | Observing | — |
//!
//! Any other (state, event) pair is refused naming the state (T3).
//!
//! A verdict leg or a re-run leaves its batch unsettled: later observes act on what it came to. A
//! record carrying `judgement` is left alone in both modes. One batch's verdict legs (judgement or
//! flip) start at least `CADENCE_MS` apart, and so do its harness-fault re-runs.
//!
//! ## Act
//!
//! | effect | class | deadline | idempotency key | refuses |
//! |---|---|---|---|---|
//! | `queue.step.observe` | store+forge (probe) | 30 s | `repo/tick` | world not RUNNING (`world guard` ExecStartPre) |
//! | `queue.step.push` | git | 60 s | `repo/remote/branch/head` | non-fast-forward (`:1528`, `:300`) |
//! | `queue.step.land` | store | 5 s | `batch_id/version` (`ops/verdict.rs:1643`, `real.rs:1857`) | state ≠ GREEN (`--expect GREEN`) |
//! | `queue.step.close_bead` | store | 5 s | `bead/sha` (`ops/helpers.rs:480`) | bead lacks submitted label (`ops/helpers.rs:476`) |
//! | `queue.step.pr_close` | forge | 30 s | `repo/pr` (`ops/verdict.rs:313`, `:947`, `:1332`) | — |
//! | `queue.step.cancel_runs` | forge | 30 s | `repo/branch` (`real.rs:782`) | — |
//! | `queue.step.rerun` | forge | 30 s | `repo/run` (`ops/verdict.rs:373`, `:1956`) | run already rerun once (`classify_fault_rerun`) |
//! | `queue.step.judgement` | unit | `unit.start` of `queue verdict <repo>`; ends on `unit.ran`, 600 s (unverified cap) | `repo/pr/head` | — (the pass reads batcher-off itself and still ejects a setup red) |
//! | `queue.step.eject` | store | 5 s | `batch/member/tip` (`ops/verdict.rs:849`) | concierge-owned batch (`:1052`) |
//! | `queue.step.reconcile` | store+forge | 60 s | `batch_id` | record opening (`ops/verdict.rs:84`) |
//! | `queue.step.sweep` | store+forge | 60 s | `repo/tick` (`ops/verdict.rs:906`) | file-era record |
//! | `queue.step.file_bug` | store | 10 s | `repo/head` (`ops/verdict.rs:687`, bash seam `Op::CreateBug`) | existing fix-forward marker |
//! | `queue.step.notify` | store (in-process mail) | 5 s | `repo/subject/head` (`real.rs:697`, `real.rs:914` forks `mail send`) | — |
//! | `queue.step.record` | host (queue dir) | 2 s | `repo/file` (`ops/verdict.rs:1124`) | — |
//! | `queue.step.cut_wanted` | — (Emit) | — | `repo/tick` | replaces the forked `batcher cut` (`real.rs:938`); wakes [[batcher-local]] / [[batcher-forge]] |
//! | `queue.step.publish_wanted` | — (Emit) | — | `repo/base_sha` | wakes [[publish]] instead of `ops/simple.rs:522` |
//!
//! A `queue.local` repo whose standing publish record's check is green also emits `publish_wanted` each tick,
//! in any batch state, until `publish` settles and deletes the record; a check that turns red or untested
//! emits it once.
//!
//! A closed or merged PR is reconciled whoever owns the batch, and the probe reads the forge no more for
//! it. A Concierge-claimed batch with a live PR is left alone (`queue::ops::concierge_claimed`); the rest
//! of the pass runs only on a batcher-owned batch.
//!
//! ## Silence
//!
//! Idle tick (no open batch, no green publish record, nothing new): one probe, no Emit, no Effect, no journal
//! line. Today the pass prints `step --all: stepped=…` every tick (`ops/simple.rs:495-505`); that line goes.
//! `Waiting` with an unchanged check status emits nothing (record only on change).
//!
//! ## Replaces
//!
//! `spira-verdict-prod.service` + `.timer`; the step lock (`lock.rs:210`); children: `bash lib.sh`
//! (`real.rs:427`), `timeout spira-lc` (`real.rs:1465-1520`), `timeout bdq` (`real.rs:361`), `forge`
//! (`real.rs:1318-1460`), `batcher cut` / `judgement-ci` (`real.rs:938`, `:873`), `mail send`
//! (`real.rs:914`), `gh-intake closeout` (`real.rs:690`),
//! `timeout hel reap-landed-branch` (`real.rs:667`, via `ops/helpers.rs:499`), `systemctl show`
//! (`real.rs:989`). Pins: `SPIRA_QUEUE_CI_MAXSEC[_<REPO>]`, `SPIRA_QUEUE_CI_IDLE_SEC[_<REPO>]`,
//! `SPIRA_QUEUE_INFRA_RETRIES`, `SPIRA_QUEUE_LOCK_WAIT`, `SPIRA_QUEUE_LOCK_STARVE_MAX`,
//! `SPIRA_QUEUE_CAPACITY_BACKOFF_{MIN,MAX}`, `SPIRA_BATCHER_ENABLE`, `SPIRA_FORGE`, `SPIRA_QUEUE_DIR`,
//! `SPIRA_MENDER_LABEL`, `SPIRA_RED_TRACKER_LABEL`, `SPIRA_INCIDENT_PRIORITY` (`seam.rs:57-80`),
//! `SPIRA_PUBLISH_RED_PRIORITY`, `SPIRA_PUBLISH_RED_ESCALATE_AFTER`, `SPIRA_MAIL_SESSION_MAILBOX`,
//! `SPIRA_LC_TIMEOUT`, `BD_TIMEOUT`, `SPIRA_REAP_TIMEOUT` (`real.rs:530-586`, `:355`, `:663`).
//!
//! ## Reverse
//!
//! Release rollback restores `spira-verdict-prod.timer`. Short of that, `Observe` mode (S4) journals
//! every act as `effect.shadowed`; `queue verdict <repo>` / `queue step <repo>` stay as operator verbs.
//!

use std::collections::BTreeMap;

use runtime::event::*;
use runtime::units::{Exit, UnitRan};
use serde::{Deserialize, Serialize};

use super::batcher_local::{green, handle_p2, interests, table_step, unit_key, On, P2};
use super::kit::{self, Act, Shape};
use crate::pr_topics::{self, Told};
use crate::watch_topics::{self, Standing, Watched};
use crate::watchers::WATCH_PUBLISH;

pub const NAME: &str = "queue.step";
pub const STREAM: &str = "task.queue.step";
pub const TICK: EventKindTag = "queue.step.tick";
pub const STATE: EventKindTag = "queue.step.state";
/// Wakes [`super::batcher_local`] / [`super::batcher_forge`] instead of a forked `batcher cut`.
pub const CUT_WANTED: EventKindTag = "queue.step.cut_wanted";
/// Wakes [`super::publish`] instead of the in-process publish (`ops/simple.rs:522`).
pub const PUBLISH_WANTED: EventKindTag = "queue.step.publish_wanted";
pub const OBSERVE: &str = "queue.step.observe";
pub const PUSH: &str = "queue.step.push";
pub const LAND: &str = "queue.step.land";
pub const CLOSE_BEAD: &str = "queue.step.close_bead";
pub const PR_CLOSE: &str = "queue.step.pr_close";
pub const CANCEL_RUNS: &str = "queue.step.cancel_runs";
pub const RERUN: &str = "queue.step.rerun";
pub const JUDGEMENT: &str = "queue.step.judgement";
pub const EJECT: &str = "queue.step.eject";
pub const RECONCILE: &str = "queue.step.reconcile";
pub const SWEEP: &str = "queue.step.sweep";
pub const FILE_BUG: &str = "queue.step.file_bug";
pub const NOTIFY: &str = "queue.step.notify";
pub const RECORD: &str = "queue.step.record";
/// Publishes `pr/<repo>/<n>` for a batch PR this task read, stamped `queue.step`.
pub const PR_TOPIC: &str = "queue.step.pr_topic";

/// The watch row a forge batch held for its owner stands on, by repo.
pub const HELD_ROW: &str = "queue-held";

pub const CADENCE_MS: u64 = 120_000;
pub const OBSERVE_DEADLINE_MS: u64 = 30_000;
/// The actor `queue verdict` takes when the leg names none.
const VERDICT_LEG_ACTOR: &str = "verdict";
/// The judgement leg's cap (the contract's unverified 600 s): a leg with no `unit.ran` by then is failed.
pub const JUDGEMENT_CAP_MS: u64 = 600_000;

pub const ACTS: &[(&str, u64)] = &[
    (PUSH, 60_000),
    (LAND, 5_000),
    (CLOSE_BEAD, 5_000),
    (PR_CLOSE, 30_000),
    (CANCEL_RUNS, 30_000),
    (RERUN, 30_000),
    (JUDGEMENT, 10_000),
    (EJECT, 10_000),
    (RECONCILE, 10_000),
    (SWEEP, 10_000),
    (FILE_BUG, 10_000),
    (NOTIFY, 5_000),
    (RECORD, 2_000),
    (PR_TOPIC, 10_000),
    (WATCH_PUBLISH, 10_000),
];
pub const EMITS: &[EventKindTag] = &[CUT_WANTED, PUBLISH_WANTED];
/// Hand-offs that wake it at once, besides its tick: batcher.forge left a batch to settle.
pub const WAKES: &[EventKindTag] = &[super::batcher_forge::SETTLE_WANTED];
pub const EFFECTS: &[&str] = &[
    runtime::units::UNIT_FACTS,
    OBSERVE,
    PUSH,
    LAND,
    CLOSE_BEAD,
    PR_CLOSE,
    CANCEL_RUNS,
    RERUN,
    JUDGEMENT,
    EJECT,
    RECONCILE,
    SWEEP,
    FILE_BUG,
    NOTIFY,
    RECORD,
    WATCH_PUBLISH,
    PR_TOPIC,
];
pub const KEYS: &[&str] = &[
    "SPIRA_QUEUE_CI_MAXSEC",
    "SPIRA_QUEUE_CI_IDLE_SEC",
    "SPIRA_QUEUE_INFRA_RETRIES",
    "SPIRA_QUEUE_LOCK_WAIT",
    "SPIRA_QUEUE_LOCK_STARVE_MAX",
    "SPIRA_QUEUE_CAPACITY_BACKOFF_MIN",
    "SPIRA_QUEUE_CAPACITY_BACKOFF_MAX",
    "SPIRA_BATCHER_ENABLE",
    "SPIRA_FORGE",
    "SPIRA_QUEUE_DIR",
    "SPIRA_MENDER_LABEL",
    "SPIRA_RED_TRACKER_LABEL",
    "SPIRA_INCIDENT_PRIORITY",
    "SPIRA_PUBLISH_RED_PRIORITY",
    "SPIRA_PUBLISH_RED_ESCALATE_AFTER",
    "SPIRA_MAIL_SESSION_MAILBOX",
    "SPIRA_LC_TIMEOUT",
];
/// Read by the queue's own verbs when a leg runs one, never by this task; `BD_TIMEOUT` is gone
/// with bd (the task's store writes ride `spira-lc`'s socket).
pub const UNREGISTERED: &[&str] = &["SPIRA_REAP_TIMEOUT", "SPIRA_QUEUE_ACTOR"];

pub const SHAPE: Shape = Shape {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    observe: OBSERVE,
    observe_deadline_ms: OBSERVE_DEADLINE_MS,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenBatch {
    pub id: String,
    pub version: u64,
    pub pr: Option<u64>,
    pub branch: String,
    /// The head the batch was sealed at.
    pub sealed_head: String,
    pub members: Vec<String>,
    /// The batch was opened by the batcher (red goes to judgement), not by the Concierge.
    pub batcher_owned: bool,
    pub owner: String,
    #[serde(default)]
    pub flip: Flip,
    /// The record carries `judgement`, in either mode.
    #[serde(default)]
    pub judged: bool,
    /// The failing checks of the PR's CI as the forge last said them; empty unless it is red, and when the check was held rather than read.
    #[serde(default)]
    pub fail: String,
}

/// What the flip rerun asks of this task for an open forge batch (queue/DESIGN-verdict.md §2.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Flip {
    #[default]
    No,
    /// The queue's verdict pass owns this check: it reruns, files the fix beads, judges.
    VerdictPass,
    /// The verdict pass already judged this red.
    Judged,
}

/// The batch record's side of [`flip_hold`]: `flip_rerun`, `flip_tests`, `judgement`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FlipRecord {
    pub rerun: bool,
    pub owed: bool,
    pub judged: bool,
}

/// `check` is `check-status`'s whole answer.
pub fn flip_hold(rec: &FlipRecord, merged: bool, check: &str) -> Flip {
    if merged && rec.owed {
        return Flip::VerdictPass;
    }
    let flipping = || rec.rerun || queue::ops::verdict::flip_candidate(check).is_some();
    match Check::of(check) {
        Check::Green if rec.owed => Flip::VerdictPass,
        Check::Red if flipping() && rec.judged => Flip::Judged,
        Check::Red if flipping() => Flip::VerdictPass,
        // A judgement the verdict pass recorded for a flip it was refused.
        Check::Red if rec.judged => Flip::Judged,
        _ => Flip::No,
    }
}

fn pr_state_of(out: &str) -> PrState {
    match out.trim() {
        "OPEN" | "open" => PrState::Open,
        "MERGED" | "merged" => PrState::Merged,
        "CLOSED" | "closed" => PrState::Closed,
        _ => PrState::None,
    }
}

/// The forge reads for one open batch; `forge` is a verb and its args to the verb's stdout.
/// A batch the task settled or saw end is not read again; an ended PR's check is read only for a flip owed.
pub type ForgeRead<'a> = &'a dyn Fn(&str, &[&str]) -> Result<String, String>;

pub fn read_forge(
    forge: ForgeRead,
    b: &mut OpenBatch,
    flip: &FlipRecord,
    mode: &str,
    rc: Option<&RepoCarry>,
) -> Result<(PrState, Check), String> {
    let Some(pr) = b.pr.map(|p| p.to_string()) else {
        return Ok((PrState::None, Check::None));
    };
    let id = Some(format!("{}:{}", b.id, b.version));
    if let Some(rc) = rc {
        if rc.ended == id {
            return Ok((rc.ended_state, Check::None));
        }
        if rc.settled == id {
            return Ok((PrState::None, Check::None));
        }
    }
    let pr_state = pr_state_of(&forge("pr-state", &[&pr])?);
    let ended = matches!(pr_state, PrState::Merged | PrState::Closed);
    let held = rc
        .and_then(|rc| rc.held_check.as_ref())
        .filter(|(held, _)| Some(held) == id.as_ref());
    if let (false, false, Some((_, check))) = (ended, b.batcher_owned, held) {
        return Ok((pr_state, *check));
    }
    let status = if ended && !(flip.owed || flip.rerun) {
        String::new()
    } else {
        forge("check-status", &[&pr, &b.branch])?
    };
    b.fail = queue::ops::verdict::red_suites_csv(&status);
    if mode == "queue" {
        b.flip = flip_hold(flip, pr_state == PrState::Merged, &status);
    }
    Ok((pr_state, Check::of(&status)))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishRec {
    pub pr: u64,
    pub head: String,
    pub branch: String,
}

/// `normalize_status` of the forge check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    #[default]
    None,
    Pending,
    Green,
    Red,
    HarnessFault,
}

impl Check {
    /// `check-status`'s first line, through `normalize_status`.
    pub fn of(status: &str) -> Check {
        match queue::ops::verdict::normalize_status(status.lines().next().unwrap_or("").trim()) {
            "pending" => Check::Pending,
            "green" => Check::Green,
            "red" => Check::Red,
            "harness_fault" => Check::HarnessFault,
            _ => Check::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    #[default]
    None,
    Open,
    Closed,
    Merged,
}

/// One repository in `queue` or `queue.local` mode.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    /// `queue` or `queue.local`.
    pub mode: String,
    pub lc_ok: bool,
    pub open_batch: Option<OpenBatch>,
    pub publish_rec: Option<PublishRec>,
    pub publish_check: Check,
    pub pr_state: PrState,
    pub check: Check,
    pub base_sha: String,
    /// The base the batch was sealed on; differing from `base_sha` is a moved base.
    pub sealed_base: Option<String>,
    pub lock_skips: u32,
    pub provisional_reds: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub repos: BTreeMap<String, Repo>,
    /// The world is RUNNING; otherwise every repo's pass refuses.
    pub world_running: bool,
    /// The batch machine is on the control store; `batch sweep` refuses otherwise.
    #[serde(default)]
    pub batches_on_store: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum State {
    #[default]
    Idle,
    Observing,
    Settling,
    Pushing,
    Landing,
    Judging,
    Cutting,
    Publishing,
    Waiting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Tick,
    NoBatchNoPublish,
    CheckPending,
    CheckGreenSealedBaseUnmoved,
    CheckGreenBaseMoved,
    CheckRedBatcherOwned,
    CheckHarnessFault,
    PrClosedOrMerged,
    /// The flip rerun hands this check to the queue's verdict pass.
    FlipDue,
    /// A batcher-owned record on the store with no PR: a `batch open` cut short.
    OpeningNoPr,
    EffectSucceeded,
    EffectFailed,
    JudgementRanOk,
    JudgementRanFailed,
    Outcome,
    /// The re-run's own outcome: what it comes to is the same batch's later check.
    RerunAnswered,
    EmittedLocal,
    EmittedForge,
    Emitted,
    /// `unit.ran` of any unit.
    UnitRan,
    /// The snapshot asks nothing of this pass: a refused, settled, foreign-owned or unchecked
    /// batch (not in the contract's table, which gives `Observing` no quiet exit).
    Nothing,
}

pub static TABLE: &[(State, Trigger, State)] = &[
    (State::Idle, Trigger::Tick, State::Observing),
    (State::Observing, Trigger::NoBatchNoPublish, State::Cutting),
    (State::Observing, Trigger::CheckPending, State::Waiting),
    (
        State::Observing,
        Trigger::CheckGreenSealedBaseUnmoved,
        State::Pushing,
    ),
    (
        State::Observing,
        Trigger::CheckGreenBaseMoved,
        State::Settling,
    ),
    (
        State::Observing,
        Trigger::CheckRedBatcherOwned,
        State::Judging,
    ),
    (
        State::Observing,
        Trigger::CheckHarnessFault,
        State::Settling,
    ),
    (State::Observing, Trigger::PrClosedOrMerged, State::Settling),
    // Never settled: the batch stays open and the next tick observes it again.
    (State::Observing, Trigger::FlipDue, State::Waiting),
    // Never settled either: a sweep inside the lease TTL leaves the record for a later one.
    (State::Observing, Trigger::OpeningNoPr, State::Waiting),
    (State::Observing, Trigger::Nothing, State::Idle),
    (State::Pushing, Trigger::EffectSucceeded, State::Landing),
    (State::Pushing, Trigger::EffectFailed, State::Idle),
    (State::Landing, Trigger::EffectSucceeded, State::Cutting),
    // Not in the contract's table, which gives a refused land no exit: the store said no.
    (State::Landing, Trigger::EffectFailed, State::Idle),
    (State::Judging, Trigger::JudgementRanOk, State::Cutting),
    (State::Judging, Trigger::JudgementRanFailed, State::Idle),
    (State::Settling, Trigger::Outcome, State::Cutting),
    (State::Settling, Trigger::RerunAnswered, State::Idle),
    (State::Cutting, Trigger::EmittedLocal, State::Publishing),
    (State::Cutting, Trigger::EmittedForge, State::Idle),
    (State::Publishing, Trigger::Emitted, State::Idle),
    (State::Waiting, Trigger::Tick, State::Observing),
];

/// Carried per repo, replacing the `lock-skips`, `publish-fault-retries`, `publish-red-streak`
/// and `publish-missing-workflow` files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCarry {
    pub state: State,
    pub lock_skips: u32,
    /// Harness-fault re-runs asked for the batch named in `fault_batch`.
    pub fault_retries: u32,
    pub red_streak: u32,
    pub alarmed_head: Option<String>,
    /// The check last recorded, so `Waiting` records only on change.
    pub last_check: Check,
    /// The publish PR and the red or untested check `publish` was last woken for.
    #[serde(default)]
    pub publish_told: Option<(u64, Check)>,
    /// The batch this machine is acting on, as `id:version`, and the last one it settled (landed,
    /// reconciled, swept or told): a settled batch the projection still shows is not acted on twice.
    #[serde(default)]
    pub batch: Option<String>,
    #[serde(default)]
    pub settled: Option<String>,
    /// The batch whose PR last read merged or closed, as `id:version`, and what it read: the probe
    /// reads the forge no more for it.
    #[serde(default)]
    pub ended: Option<String>,
    #[serde(default)]
    pub ended_state: PrState,
    /// The judgement leg's unit key and when it started.
    #[serde(default)]
    pub leg: Option<String>,
    #[serde(default)]
    pub leg_at_ms: u64,
    /// The batch that last leg was for, as `id:version`; kept after the leg ends to space the next.
    #[serde(default)]
    pub leg_batch: Option<String>,
    /// The batch whose harness fault was last acted on, and when.
    #[serde(default)]
    pub fault_batch: Option<String>,
    #[serde(default)]
    pub fault_at_ms: u64,
    /// The base the judged batch was read on, for the cut its green judgement wants.
    #[serde(default)]
    pub base: String,
    /// The repo's mode when the judgement started (`queue.local` cuts and publishes, a forge repo cuts).
    #[serde(default)]
    pub mode: String,
    /// The `pr/<repo>/<n>` states this task has published for the repo's batch PRs.
    #[serde(default)]
    pub told: Told,
    /// The batch whose failed judgement was told, so its re-driven legs mail no more.
    #[serde(default)]
    pub failed_said: Option<String>,
    /// What this repo's pass is waiting on outside the scheduler, for the task table.
    #[serde(default)]
    pub waiting: Option<Waiting>,
    /// A batch held for its owner, as `id:version`, and the check it answered: read once, then only its PR's state.
    #[serde(default)]
    pub held_check: Option<(String, Check)>,
}

/// An outside wait as the carry holds it; `since_ms` stays while the rest of it holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub on: String,
    pub id: String,
    pub pr: Option<u64>,
    pub owner: String,
    pub since_ms: u64,
    pub ends_by: String,
}

impl Waiting {
    fn same_wait(&self, o: &Waiting) -> bool {
        (&self.on, &self.id, self.pr, &self.ends_by) == (&o.on, &o.id, o.pr, &o.ends_by)
    }
}

/// The waits the carried body holds, one per waiting repo; a body that does not parse is named, never a panic.
pub fn waits(body: &str) -> Vec<runtime::engine::Wait> {
    let carry: Carry = if body.is_empty() {
        Carry::default()
    } else {
        match serde_json::from_str(body) {
            Ok(c) => c,
            Err(e) => {
                return vec![runtime::engine::Wait {
                    on: "host".into(),
                    id: "carry unreadable".into(),
                    pr: None,
                    repo: None,
                    since_ms: None,
                    ends_by: e.to_string(),
                }]
            }
        }
    };
    carry
        .repos
        .iter()
        .filter_map(|(repo, rc)| {
            let w = rc.waiting.as_ref()?;
            Some(runtime::engine::Wait {
                on: w.on.clone(),
                id: w.id.clone(),
                pr: w.pr,
                repo: Some(repo.clone()),
                since_ms: Some(w.since_ms),
                ends_by: w.ends_by.clone(),
            })
        })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub repos: BTreeMap<String, RepoCarry>,
    #[serde(default)]
    pub watch: Watched,
}

/// Everything one act carries as its input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub repo: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub batch: String,
    #[serde(default)]
    pub version: u64,
    #[serde(default)]
    pub pr: Option<u64>,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub head: String,
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default)]
    pub bead: String,
    /// RECORD's file under `queue/<repo>/`, NOTIFY's subject, FILE_BUG's title.
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub unit: String,
}

impl Step {
    fn on(repo: &str, mode: &str) -> Step {
        Step {
            repo: repo.into(),
            mode: mode.into(),
            ..Step::default()
        }
    }

    fn act(&self, effect: &str) -> Act {
        Act::new(effect, self.key.clone())
            .with_input(serde_json::to_string(self).unwrap_or_default())
    }
}

/// The judgement leg: the queue's verdict pass owns every kind of red.
pub fn verdict_leg_argv(bin: String, repo: &str) -> Vec<String> {
    vec![bin, "verdict".into(), repo.into()]
}

/// The pinned values `decide` reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub infra_retries: u64,
}

impl Default for Policy {
    /// The registered default (`spira/conf.d/SPIRA_QUEUE_INFRA_RETRIES`).
    fn default() -> Self {
        Policy { infra_retries: 2 }
    }
}

impl Policy {
    pub fn pinned(pinned: &BTreeMap<String, String>) -> Policy {
        Policy {
            infra_retries: pinned
                .get("SPIRA_QUEUE_INFRA_RETRIES")
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(Policy::default().infra_retries),
        }
    }
}

pub fn step(state: State, event: Trigger) -> Result<State, String> {
    table_step(NAME, TABLE, state, event)
}

fn id_of(b: &OpenBatch) -> String {
    format!("{}:{}", b.id, b.version)
}

struct Machine<'a> {
    repo: &'a str,
    mode: String,
    rc: RepoCarry,
    acts: Vec<Act>,
    now_ms: u64,
    wait: Option<Waiting>,
}

impl Machine<'_> {
    fn go(&mut self, on: Trigger) -> bool {
        step(self.rc.state, on).map(|to| self.rc.state = to).is_ok()
    }

    /// The topic of PR `pr` in `state`, unless it was told already.
    fn say(&mut self, pr: u64, state: &str, fail: &str) {
        let said = self
            .rc
            .told
            .say(self.repo, pr, state, "", fail, self.now_ms / 1000);
        self.acts
            .extend(said.map(|topics| pr_topics::act(PR_TOPIC, &topics)));
    }

    /// The open batch's PR as the forge showed it: its checks' state while open, and how it ended.
    fn say_batch(&mut self, repo: &Repo) {
        let Some((b, pr)) = repo.open_batch.as_ref().and_then(|b| Some((b, b.pr?))) else {
            self.rc.told.forget_open_except(0);
            return;
        };
        self.rc.told.forget_open_except(pr);
        match repo.pr_state {
            PrState::Merged => self.say(pr, pr_topics::MERGED, ""),
            PrState::Closed => self.say(pr, pr_topics::CLOSED, ""),
            PrState::Open => {
                let check = match repo.check {
                    Check::Red => "red",
                    Check::Green => "green",
                    _ => "",
                };
                self.say(pr, pr_topics::open_state(check), &b.fail);
            }
            PrState::None => {}
        }
    }

    /// Whether this batch was last driven at `at_ms` too recently: a settle wake comes far sooner than the cadence.
    fn too_soon(&self, last: &Option<String>, at_ms: u64) -> bool {
        *last == self.rc.batch && self.now_ms.saturating_sub(at_ms) < CADENCE_MS
    }

    fn step_of(&self) -> Step {
        let (batch, version) = self
            .rc
            .batch
            .as_deref()
            .and_then(|b| b.rsplit_once(':'))
            .map_or((String::new(), 0), |(b, v)| {
                (b.to_string(), v.parse().unwrap_or(0))
            });
        Step {
            batch,
            version,
            ..Step::on(self.repo, &self.mode)
        }
    }

    fn notify(&mut self, subject: String, body: String, head: &str) {
        self.acts.push(
            Step {
                key: format!("{}/{subject}/{head}", self.repo),
                subject,
                body,
                head: head.into(),
                ..self.step_of()
            }
            .act(NOTIFY),
        );
    }

    /// The batch is done with: it is not acted on again.
    fn settle(&mut self) {
        self.rc.settled = self.rc.batch.take().or(self.rc.settled.take());
        self.rc.leg = None;
    }

    /// The batch may still be open: the next observe reads it again.
    fn release(&mut self) {
        self.rc.batch = None;
        self.rc.leg = None;
    }

    /// `Cutting` and on: a cut is wanted, and a local repo's publish after it.
    fn cut(&mut self, base: &str) {
        let input = serde_json::json!({ "repo": self.repo, "mode": self.mode }).to_string();
        self.acts.push(
            Act::new(CUT_WANTED, format!("{}/{}", self.repo, self.now_ms))
                .with_input(input.clone()),
        );
        if self.mode == "queue.local" {
            self.go(Trigger::EmittedLocal);
            self.acts
                .push(Act::new(PUBLISH_WANTED, format!("{}/{base}", self.repo)).with_input(input));
            self.go(Trigger::Emitted);
        } else {
            self.go(Trigger::EmittedForge);
        }
    }

    fn judgement_failed(&mut self, why: &str) {
        self.go(Trigger::JudgementRanFailed);
        let b = self.step_of();
        // The engine refuses a repeated key only while the first is in flight.
        if self.rc.failed_said != self.rc.batch {
            self.notify(
                format!("judgement for {} failed", b.batch),
                why.to_string(),
                &b.batch,
            );
            self.rc.failed_said = self.rc.batch.clone();
        }
        // Never settled: a still-red batch must be driven again.
        self.release();
        self.rc.base.clear();
        self.rc.mode.clear();
    }

    /// The judgement leg ended with `exit` (its `unit.ran`, on this task's stream): a green
    /// judgement is recorded and the cut wanted on the base the batch was judged on.
    fn judged(&mut self, exit: Exit) {
        if green(exit) {
            self.go(Trigger::JudgementRanOk);
            let leg = self.rc.leg.clone().unwrap_or_default();
            self.acts.push(
                Step {
                    subject: "judgement".into(),
                    body: leg,
                    key: format!("{}/judgement", self.repo),
                    ..self.step_of()
                }
                .act(RECORD),
            );
            let base = std::mem::take(&mut self.rc.base);
            self.rc.mode.clear();
            self.cut(&base);
            // Never settled: the pass also exits 0 with the batch open (a re-run in flight, a busy lock).
            self.release();
        } else {
            self.judgement_failed(
                "the queue's verdict pass on a red batch failed; the next tick drives it again",
            );
        }
    }

    fn observe(&mut self, policy: &Policy, repo: &Repo, batches_on_store: bool) {
        self.observe_batch(policy, repo, batches_on_store);
        let prior = self.rc.waiting.take();
        let wait = if self.rc.state == State::Judging {
            self.rc.leg.clone().map(|id| {
                self.waiting(
                    "unit",
                    id,
                    None,
                    "",
                    "verdict leg unit.ran",
                    self.rc.leg_at_ms,
                )
            })
        } else {
            self.wait.take()
        };
        let wait = wait.or_else(|| {
            let rec = repo
                .publish_rec
                .as_ref()
                .filter(|_| repo.publish_check == Check::Pending)?;
            Some(self.waiting(
                "pr",
                format!("#{}", rec.pr),
                Some(rec.pr),
                "",
                "publish PR check",
                self.now_ms,
            ))
        });
        self.rc.waiting = wait.map(|w| match prior {
            Some(p) if p.same_wait(&w) => p,
            _ => w,
        });
    }

    fn waiting(
        &self,
        on: &str,
        id: String,
        pr: Option<u64>,
        owner: &str,
        ends_by: &str,
        since_ms: u64,
    ) -> Waiting {
        Waiting {
            on: on.into(),
            id,
            pr,
            owner: owner.into(),
            since_ms,
            ends_by: ends_by.into(),
        }
    }

    fn observe_batch(&mut self, policy: &Policy, repo: &Repo, batches_on_store: bool) {
        if self.rc.state == State::Judging {
            // The leg's end arrives as its own `unit.ran` (`on_ran`); none by the cap is a failure.
            if self.now_ms.saturating_sub(self.rc.leg_at_ms) > JUDGEMENT_CAP_MS {
                self.judgement_failed("the queue's verdict pass on a red batch did not finish in time; the next tick drives it again");
            }
            return;
        }
        if !matches!(self.rc.state, State::Idle | State::Waiting) {
            return;
        }
        self.go(Trigger::Tick);
        let Some(b) = &repo.open_batch else {
            // No batch: the repo's cut and publish are their own tasks' ticks; nothing is wanted
            // until a batch here settles (silence: an idle repo asks for nothing).
            self.go(Trigger::NoBatchNoPublish);
            if self.mode == "queue.local" {
                self.go(Trigger::EmittedLocal);
                self.go(Trigger::Emitted);
            } else {
                self.go(Trigger::EmittedForge);
            }
            self.rc.last_check = Check::None;
            return;
        };
        let id = id_of(b);
        let ended = matches!(repo.pr_state, PrState::Closed | PrState::Merged);
        // A settled batch is done with; a Concierge-claimed one with a live PR is its owner's.
        let settled = self.rc.settled.as_deref() == Some(id.as_str());
        if settled || (!ended && queue::ops::concierge_claimed(&b.owner, VERDICT_LEG_ACTOR)) {
            if !settled {
                self.wait = Some(self.waiting(
                    "batch",
                    id,
                    b.pr,
                    &b.owner,
                    &format!("owner {}", b.owner),
                    self.now_ms,
                ));
            }
            self.go(Trigger::Nothing);
            return;
        }
        self.rc.batch = Some(id.clone());
        let at = Step {
            pr: b.pr,
            branch: b.branch.clone(),
            head: b.sealed_head.clone(),
            members: b.members.clone(),
            ..self.step_of()
        };
        if b.flip == Flip::VerdictPass && (b.batcher_owned || repo.pr_state == PrState::Merged) {
            if self.too_soon(&self.rc.leg_batch, self.rc.leg_at_ms) {
                self.rc.batch = None;
                self.go(Trigger::Nothing);
                self.rc.last_check = repo.check;
                return;
            }
            self.rc.leg_at_ms = self.now_ms;
            self.rc.leg_batch = self.rc.batch.clone();
            self.go(Trigger::FlipDue);
            self.acts.push(
                Step {
                    key: format!("{}/flip/{}", b.id, self.now_ms),
                    ..at
                }
                .act(RECONCILE),
            );
            self.rc.last_check = repo.check;
            return;
        }
        if (b.judged || b.flip == Flip::Judged) && !ended {
            self.rc.batch = None;
            self.go(Trigger::Nothing);
            self.rc.last_check = repo.check;
            return;
        }
        if ended {
            self.rc.ended = Some(id);
            self.rc.ended_state = repo.pr_state;
            self.go(Trigger::PrClosedOrMerged);
            self.acts.push(
                Step {
                    key: b.id.clone(),
                    ..at
                }
                .act(RECONCILE),
            );
            return;
        }
        if b.batcher_owned && b.pr.is_none() && batches_on_store {
            self.go(Trigger::OpeningNoPr);
            self.acts.push(
                Step {
                    key: format!("{}/opening/{}", self.repo, self.now_ms),
                    ..at
                }
                .act(SWEEP),
            );
            self.rc.batch = None;
            self.rc.last_check = repo.check;
            return;
        }
        match repo.check {
            // A hand-opened batch's push, judgement, sweep and rerun stay with whoever opened it.
            _ if !b.batcher_owned => {
                self.wait = Some(self.waiting(
                    "batch",
                    id_of(b),
                    b.pr,
                    &b.owner,
                    &format!("owner {}", b.owner),
                    self.now_ms,
                ));
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            }
            Check::Pending => {
                self.wait = Some(self.waiting(
                    "check",
                    id_of(b),
                    b.pr,
                    &b.owner,
                    "CI check conclusion",
                    self.now_ms,
                ));
                self.go(Trigger::CheckPending);
            }
            Check::Green
                if repo
                    .sealed_base
                    .as_deref()
                    .is_none_or(|s| s == repo.base_sha) =>
            {
                self.go(Trigger::CheckGreenSealedBaseUnmoved);
                self.acts.push(
                    Step {
                        key: format!("{}/{}/{}", self.repo, b.branch, b.sealed_head),
                        ..at
                    }
                    .act(PUSH),
                );
            }
            Check::Green => {
                // The base moved under a green batch: the queue's own pass rebuilds it on the new
                // base (`base_moved`, `ops/verdict.rs:1692`); its sweep is that leg.
                self.go(Trigger::CheckGreenBaseMoved);
                self.acts.push(
                    Step {
                        key: format!("{}/{}", self.repo, self.now_ms),
                        ..at
                    }
                    .act(SWEEP),
                );
            }
            Check::Red if self.too_soon(&self.rc.leg_batch, self.rc.leg_at_ms) => {
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            }
            // The forge may not show the last re-run yet: neither spend a retry nor give up.
            Check::HarnessFault if self.too_soon(&self.rc.fault_batch, self.rc.fault_at_ms) => {
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            }
            Check::Red => {
                self.go(Trigger::CheckRedBatcherOwned);
                let unit = unit_key(
                    self.repo,
                    &format!("{}/{}", b.id, b.sealed_head),
                    "judgement",
                    1,
                );
                self.rc.leg = Some(unit.clone());
                self.rc.leg_at_ms = self.now_ms;
                self.rc.leg_batch = self.rc.batch.clone();
                self.rc.base = repo.base_sha.clone();
                self.rc.mode = self.mode.clone();
                self.acts.push(
                    Step {
                        key: unit.clone(),
                        unit,
                        ..at
                    }
                    .act(JUDGEMENT),
                );
            }
            Check::HarnessFault => {
                self.go(Trigger::CheckHarnessFault);
                if self.rc.fault_batch != self.rc.batch {
                    self.rc.fault_retries = 0;
                }
                self.rc.fault_at_ms = self.now_ms;
                self.rc.fault_batch = self.rc.batch.clone();
                if queue::ops::verdict::classify_fault_rerun(
                    u64::from(self.rc.fault_retries),
                    policy.infra_retries,
                ) {
                    self.rc.fault_retries += 1;
                    self.acts.push(
                        Step {
                            key: format!("{}/{}", self.repo, b.branch),
                            ..at
                        }
                        .act(RERUN),
                    );
                } else {
                    let (subject, head) = (
                        format!("batch {} harness fault — retries spent", b.id),
                        b.sealed_head.clone(),
                    );
                    self.acts.push(
                        Step {
                            key: format!("{}/{subject}/{head}", self.repo),
                            subject,
                            body: format!(
                                "CI on {} never tested the head after {} re-runs",
                                b.branch, self.rc.fault_retries
                            ),
                            ..at
                        }
                        .act(NOTIFY),
                    );
                }
            }
            _ => {
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            }
        }
        self.rc.last_check = repo.check;
    }

    fn outcome(&mut self, effect: &str, ok: bool, body: &str, s: &Step) {
        let lost = !ok && body == runtime::engine::LOST_AT_RESTART;
        match (self.rc.state, effect) {
            // Whether it ran is unknown, so it is no refusal. Both are safe to repeat.
            (State::Pushing, PUSH) | (State::Landing, LAND) if lost => {
                self.acts.push(s.act(effect))
            }
            (State::Judging, JUDGEMENT) if lost => {}
            (State::Pushing, PUSH) if ok => {
                self.go(Trigger::EffectSucceeded);
                self.acts.push(
                    Step {
                        key: format!("{}/{}", s.batch, s.version),
                        ..s.clone()
                    }
                    .act(LAND),
                );
            }
            (State::Pushing, PUSH) => {
                self.go(Trigger::EffectFailed);
                self.notify(
                    format!(
                        "batch {} not landed — the fast-forward was refused",
                        s.batch
                    ),
                    body.trim().to_string(),
                    &s.head,
                );
                self.rc.batch = None;
            }
            (State::Landing, LAND) if ok => {
                self.go(Trigger::EffectSucceeded);
                if let Some(pr) = s.pr {
                    self.say(pr, pr_topics::MERGED, "");
                }
                for m in &s.members {
                    self.acts.push(
                        Step {
                            bead: m.clone(),
                            key: format!("{m}/{}", s.head),
                            ..s.clone()
                        }
                        .act(CLOSE_BEAD),
                    );
                }
                self.cut(&s.head);
                self.settle();
            }
            (State::Landing, LAND) => {
                self.go(Trigger::EffectFailed);
                self.notify(
                    format!("batch {} pushed but not landed on the store", s.batch),
                    body.trim().to_string(),
                    &s.head,
                );
                self.rc.batch = None;
            }
            (State::Judging, JUDGEMENT) if !ok => {
                self.judgement_failed(&format!("the judgement did not start: {}", body.trim()))
            }
            (State::Settling, RERUN) => {
                self.go(Trigger::RerunAnswered);
                self.release();
            }
            (State::Settling, RECONCILE | SWEEP | NOTIFY) => {
                self.go(Trigger::Outcome);
                self.cut(&s.head);
                self.settle();
            }
            _ => {}
        }
    }
}

fn store(carry: &mut Carry, repo: &str, rc: RepoCarry) {
    if rc == RepoCarry::default() {
        carry.repos.remove(repo);
    } else {
        carry.repos.insert(repo.to_string(), rc);
    }
}

/// A repo not yet carried waits a pass rather than push the record past [`crate::CARRY_BYTES`].
pub fn admits<T: Serialize>(carry: &T) -> bool {
    serde_json::to_string(carry).is_ok_and(|s| s.len() <= crate::CARRY_BYTES)
}

pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    decide_with(&Policy::default(), carry, snap, 0)
}

/// `decide` with the pinned policy and the observe's time.
pub fn decide_with(
    policy: &Policy,
    carry: &Carry,
    snap: &Snapshot,
    now_ms: u64,
) -> (Carry, Vec<Act>) {
    let (mut next, mut acts) = (carry.clone(), vec![]);
    if !snap.world_running {
        return (next, acts);
    }
    for (name, repo) in snap.repos.iter().filter(|(_, r)| r.lc_ok) {
        let mut m = Machine {
            repo: name,
            mode: repo.mode.clone(),
            rc: carry.repos.get(name).cloned().unwrap_or_default(),
            acts: vec![],
            now_ms,
            wait: None,
        };
        m.say_batch(repo);
        m.observe(policy, repo, snap.batches_on_store);
        m.rc.held_check =
            held_batch(repo).map(|(b, check)| (format!("{}:{}", b.id, b.version), check));
        let publish = repo
            .publish_rec
            .as_ref()
            .filter(|_| repo.mode == "queue.local");
        let concluded = publish
            .filter(|_| matches!(repo.publish_check, Check::Red | Check::HarnessFault))
            .map(|rec| (rec.pr, repo.publish_check));
        // Green is said every tick until publish settles it; any other verdict once.
        let wanted = publish.filter(|_| {
            repo.publish_check == Check::Green
                || (concluded.is_some() && concluded != m.rc.publish_told)
        });
        m.rc.publish_told = concluded;
        let before = next.clone();
        store(&mut next, name, m.rc);
        if !carry.repos.contains_key(name) && !admits(&next) {
            next = before;
            continue;
        }
        acts.extend(m.acts);
        if let Some(rec) = wanted {
            let input = serde_json::json!({ "repo": name, "mode": repo.mode }).to_string();
            acts.push(
                Act::new(
                    PUBLISH_WANTED,
                    format!("{name}/publish/{}/{now_ms}", rec.pr),
                )
                .with_input(input),
            );
        }
    }
    let mut held: Vec<Standing> = next
        .watch
        .held
        .iter()
        .filter(|h| snap.repos.get(&h.subject).is_some_and(|r| !r.lc_ok))
        .cloned()
        .collect();
    for (name, repo) in snap.repos.iter().filter(|(_, r)| r.lc_ok) {
        if let Some((b, check)) = held_batch(repo) {
            let id = format!("{}:{}:{}", b.id, b.version, b.owner);
            held.push(next.watch.kept(&id, name, || held_line(name, b, check)));
        }
    }
    acts.extend(next.watch.pass(HELD_ROW, held, now_ms).map(Act::from));
    (next, acts)
}

/// The open batch of `repo` that waits on an owner other than the batcher, once its CI has answered.
fn held_batch(repo: &Repo) -> Option<(&OpenBatch, Check)> {
    let b = repo
        .open_batch
        .as_ref()
        .filter(|b| !b.batcher_owned && b.pr.is_some() && repo.pr_state == PrState::Open)?;
    matches!(repo.check, Check::Green | Check::Red | Check::HarnessFault).then_some((b, repo.check))
}

fn held_line(repo: &str, b: &OpenBatch, check: Check) -> String {
    let answer = match check {
        Check::Green => "green",
        Check::Red => "red",
        _ => "harness_fault",
    };
    let release = if queue::ops::concierge_claimed(&b.owner, VERDICT_LEG_ACTOR) {
        format!(", or queue release {repo}")
    } else {
        String::new()
    };
    format!("batch {} PR #{} CI {answer}: held for {} — settle with queue verdict {repo} as {}{release}", b.id, b.pr.unwrap_or_default(), b.owner, b.owner)
}

/// When a clock the carry holds next runs out: the judgement cap past its leg's start, and the spacing after the
/// last harness fault of the batch still waiting. A leg's spacing arms no look: a delivery wakes the batch.
pub fn next_due(carry: &Carry, now_ms: u64) -> Option<u64> {
    carry
        .repos
        .values()
        .flat_map(|rc| {
            let judging =
                (rc.state == State::Judging).then_some(rc.leg_at_ms + JUDGEMENT_CAP_MS + 1);
            let spaced = |last: &Option<String>, at: u64| {
                (*last == rc.batch && rc.batch.is_some()).then_some(at + CADENCE_MS)
            };
            [judging, spaced(&rc.fault_batch, rc.fault_at_ms)]
        })
        .flatten()
        .filter(|at| *at > now_ms)
        .min()
}

/// The judgement leg's end, delivered on this task's stream: the repo judging it moves at once.
pub fn on_ran(carry: &Carry, ran: &UnitRan, now_ms: u64) -> Option<(Carry, Vec<Act>)> {
    let key = ran.key_for(NAME)?;
    let (repo, rc) = carry
        .repos
        .iter()
        .find(|(_, rc)| rc.state == State::Judging && rc.leg.as_deref() == Some(key.as_str()))?;
    let mut next = carry.clone();
    let mut m = Machine {
        repo,
        mode: rc.mode.clone(),
        rc: rc.clone(),
        acts: vec![],
        now_ms,
        wait: None,
    };
    m.judged(ran.exit);
    let acts = m.acts;
    store(&mut next, repo, m.rc);
    Some((next, acts))
}

pub fn on_outcome(
    carry: &Carry,
    effect: &str,
    ok: bool,
    body: &str,
    s: &Step,
    now_ms: u64,
) -> (Carry, Vec<Act>) {
    let mut next = carry.clone();
    let mut m = Machine {
        repo: &s.repo,
        mode: s.mode.clone(),
        rc: carry.repos.get(&s.repo).cloned().unwrap_or_default(),
        acts: vec![],
        now_ms,
        wait: None,
    };
    m.outcome(effect, ok, body, s);
    let acts = m.acts;
    store(&mut next, &s.repo, m.rc);
    (next, acts)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueStep {
    pub pinned: BTreeMap<String, String>,
    pub policy: Policy,
    interests: Vec<EventKindTag>,
}

impl QueueStep {
    pub fn new(pinned: BTreeMap<String, String>) -> Self {
        QueueStep {
            policy: Policy::pinned(&pinned),
            pinned,
            interests: interests(TICK, WAKES),
        }
    }

    pub fn from_settings(settings: &crate::Settings) -> Self {
        Self::new(kit::pin(settings, NAME, KEYS))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, kit::Retrying::new(self, &SHAPE, CADENCE_MS))
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("queue.step/boot", STREAM, EventKind::new(TICK, ""))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "repos",
        drop: &[],
    },
    runtime::rows::Part::Field("watch"),
];

impl Handler for QueueStep {
    fn interests(&self) -> &[EventKindTag] {
        &self.interests
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 == STREAM {
            if let Some(again) =
                watch_topics::again(view, ev, &kit::carry::<Carry>(&SHAPE, view).watch.published)
            {
                return vec![Command::Effect(again)];
            }
        }
        let observed = |carry: &Carry, body: &str| {
            serde_json::from_str::<Snapshot>(body)
                .ok()
                .map(|snap| decide_with(&self.policy, carry, &snap, ev.at))
        };
        let outcome = |carry: &Carry, effect: &str, ok: bool, body: &str, input: &str| {
            match serde_json::from_str::<Step>(input) {
                Ok(s) => on_outcome(carry, effect, ok, body, &s, ev.at),
                Err(_) => (carry.clone(), vec![]),
            }
        };
        let ran = |carry: &Carry, r: &UnitRan| on_ran(carry, r, ev.at);
        let legs = |carry: &Carry| {
            carry
                .repos
                .values()
                .filter(|rc| rc.state == State::Judging)
                .filter_map(|rc| rc.leg.clone())
                .collect()
        };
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
                due: next_due,
            },
        )
    }
}

/// The runners: forge verbs through `forge::client` (gh its only child), git as a child through
/// `runtime::ports::Proc`, the store over `spira-lc`'s socket, mail in-process, and the queue's
/// own verbs (`verdict`, `batch sweep`, `eject`) as unit legs.
pub mod edge {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use queue::ports::Lc as _;
    use runtime::ports::{Proc, ProcSpec, SysProc};
    use spira_config::process::{cfg, cfg_parse};
    use spira_config::repos::Registry;
    use spira_store::lc_call::LcClient;

    use super::super::batcher_local::edge::start_unit;
    use super::{Check, OpenBatch, PrState, PublishRec, Repo, Snapshot, Step};
    use crate::{EffectSpec, Effects};

    pub const ACTOR: &str = "queue.step";

    pub fn step(spec: &EffectSpec) -> Result<Step, String> {
        serde_json::from_str(&spec.input).map_err(|e| format!("{}: bad input: {e}", spec.name))
    }

    pub fn registry() -> Result<Registry, String> {
        let home = spira_config::resolve::locate_home_for_process()?;
        Ok(Registry::from_env(Default::default(), &home))
    }

    pub fn root(reg: &Registry, repo: &str) -> Result<PathBuf, String> {
        reg.root(repo)
            .map(PathBuf::from)
            .ok_or_else(|| format!("{repo}: the registry has no row for it"))
    }

    pub fn forge() -> Result<PathBuf, String> {
        cfg("SPIRA_FORGE").map(PathBuf::from)
    }

    /// One forge verb, in this process.
    pub fn forge_call(
        repo: &Path,
        verb: &str,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> Result<forge::client::Reply, String> {
        Ok(forge::client::run(
            &forge::client::route_of(&forge()?),
            verb,
            repo,
            args,
            input,
        ))
    }

    /// One git command in `dir`, a child through the Proc port; its stdout, or why it failed.
    pub fn git(dir: &Path, args: &[&str], deadline: Duration) -> Result<String, String> {
        git_with(Path::new("git"), dir, args, deadline)
    }

    /// [`git`] through the given git program.
    pub fn git_with(
        prog: &Path,
        dir: &Path,
        args: &[&str],
        deadline: Duration,
    ) -> Result<String, String> {
        git_through(&SysProc, prog, dir, args, deadline)
    }

    /// [`git_with`] through the given Proc port.
    pub fn git_through(
        proc: &dyn Proc,
        prog: &Path,
        dir: &Path,
        args: &[&str],
        deadline: Duration,
    ) -> Result<String, String> {
        let mut all = vec!["-C".to_string(), dir.display().to_string()];
        all.extend(args.iter().map(|a| a.to_string()));
        let spec = ProcSpec {
            prog: prog.display().to_string(),
            args: all,
            stdin: vec![],
            deadline,
        };
        let mut out = proc.run(&spec)?;
        if out.code != Some(0) {
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            if clear_stale_lock(&stderr, dir) {
                out = proc.run(&spec)?;
            }
        }
        if out.code == Some(0) {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            Err(format!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    /// Removes the stale lock `stderr` names and logs it; true when the command is worth running again.
    fn clear_stale_lock(stderr: &str, dir: &Path) -> bool {
        if spira_config::git_lock::lock_in(stderr).is_none() {
            return false;
        }
        let resolved = cfg_parse::<u64>("SPIRA_GIT_LOCK_STALE_SECS")
            .and_then(|secs| cfg("SPIRA_RUN").map(|run| (secs, PathBuf::from(run))));
        match resolved {
            Ok((secs, run)) => match spira_config::git_lock::recover(
                stderr,
                dir,
                secs,
                std::time::SystemTime::now(),
            ) {
                Some(line) => {
                    queue::ops::landing_log(&run, &line);
                    true
                }
                None => false,
            },
            Err(e) => {
                eprintln!("a git lock is left in place: {e}");
                false
            }
        }
    }

    pub fn lc(e: &Effects) -> LcClient {
        LcClient::socket(&e.world.lc_socket)
    }

    fn json<T: serde::Serialize>(v: &T) -> Result<String, String> {
        serde_json::to_string(v).map_err(|e| e.to_string())
    }

    /// `queue/<repo>/<name>` as `key=value` lines.
    pub fn queue_kv(
        e: &Effects,
        repo: &str,
        name: &str,
    ) -> Option<std::collections::BTreeMap<String, String>> {
        let text = std::fs::read_to_string(e.world.queue_dir.join(repo).join(name)).ok()?;
        Some(
            text.lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .collect(),
        )
    }

    fn flip_record_of(r: &store_view::Record) -> super::FlipRecord {
        super::FlipRecord {
            rerun: r.get("flip_rerun").is_some(),
            owed: r.get("flip_tests").is_some(),
            judged: r.get("judgement").is_some(),
        }
    }

    /// The store's round record as the snapshot carries it; `flip` is the forge's check to say.
    pub fn open_batch_of(r: store_view::Record) -> OpenBatch {
        OpenBatch {
            version: r
                .get("version")
                .and_then(|v| v.parse().ok())
                .unwrap_or_default(),
            pr: r
                .get("pr")
                .and_then(|v| v.trim_start_matches('#').parse().ok()),
            branch: r.get("branch").unwrap_or_default().to_string(),
            sealed_head: r.get("head").unwrap_or_default().to_string(),
            members: r
                .get("members")
                .unwrap_or_default()
                .split([' ', ','])
                .filter(|m| !m.is_empty())
                .map(|m| m.split([':', '@']).next().unwrap_or(m).to_string())
                .collect(),
            batcher_owned: r.get("owner") == Some("batcher"),
            owner: r.get("owner").unwrap_or_default().to_string(),
            flip: super::Flip::No,
            judged: flip_record_of(&r).judged,
            fail: String::new(),
            id: r.id,
        }
    }

    /// The probe: per `queue`/`queue.local` repo, the open batch from the store's batch view, its
    /// PR state and check from the forge, the publish record and the base.
    pub fn observe(e: &Effects, _input: &str, spec: &EffectSpec) -> Result<String, String> {
        let carry: super::Carry = serde_json::from_str(&spec.input).unwrap_or_default();
        e.pr_topics.track(
            super::NAME,
            carry
                .repos
                .iter()
                .flat_map(|(repo, rc)| rc.told.open_topics(repo))
                .collect(),
        );
        let reg = registry()?;
        let lc = lc(e);
        let view = store_view::Projection::hot(lc.clone())?;
        view.batches_current().map_err(|e| e.to_string())?;
        let lc_ok = match store_view::shared() {
            Some(held) => held
                .rows(&store_view::RowQuery {
                    states: &["IN_DELIVERY"],
                    ..Default::default()
                })
                .is_some_and(|r| r.is_ok()),
            None => lc
                .call(&["list", "--state", "IN_DELIVERY"])
                .is_ok_and(|r| r.code == 0),
        };
        // Every field is named: a defaulted `batches_on_store` would silently stop the opening sweep.
        let mut snap = Snapshot {
            repos: Default::default(),
            world_running: !e.world.run_dir.join("world.halted").exists(),
            batches_on_store: e.world.batches_on_store,
        };
        for name in reg.names().into_iter().filter(|n| reg.land_queued(n)) {
            let dir = root(&reg, &name)?;
            let mode = reg.land(&name);
            let record = view
                .batch_view(&name)
                .map_err(|e| e.to_string())?
                .value
                .open;
            let flip_record = record.as_ref().map(flip_record_of).unwrap_or_default();
            let mut open_batch = record.map(open_batch_of);
            let (mut pr_state, mut check) = (PrState::None, Check::None);
            if let Some(b) = &mut open_batch {
                let forge = |verb: &str, args: &[&str]| {
                    forge_call(&dir, verb, args, None).map(|r| r.stdout().unwrap_or_default())
                };
                (pr_state, check) =
                    super::read_forge(&forge, b, &flip_record, &mode, carry.repos.get(&name))?;
            }
            let publish_rec = queue_kv(e, &name, "publish").and_then(|kv| {
                Some(PublishRec {
                    pr: kv.get("pr")?.trim_start_matches('#').parse().ok()?,
                    head: kv.get("head").cloned().unwrap_or_default(),
                    branch: kv.get("branch").cloned().unwrap_or_default(),
                })
            });
            let mut publish_check = Check::None;
            if let Some(rec) = &publish_rec {
                let status = forge_call(
                    &dir,
                    "check-status",
                    &[&rec.pr.to_string(), &rec.branch],
                    None,
                )?
                .stdout()
                .unwrap_or_default();
                publish_check = Check::of(&status);
            }
            let landref = spira_config::repos::landref(&reg, &name).unwrap_or_default();
            let base_sha = spira_config::git_refs::sha_of(std::path::Path::new(&dir), &landref)
                .unwrap_or_else(|| {
                    git(&dir, &["rev-parse", &landref], Duration::from_secs(10)).unwrap_or_default()
                });
            let sealed_base = open_batch
                .as_ref()
                .and_then(|_| queue_kv(e, &name, "batch"))
                .and_then(|kv| kv.get("base").cloned());
            snap.repos.insert(
                name,
                Repo {
                    mode,
                    lc_ok,
                    open_batch,
                    publish_rec,
                    publish_check,
                    pr_state,
                    check,
                    base_sha,
                    sealed_base,
                    ..Repo::default()
                },
            );
        }
        json(&snap)
    }

    /// `act`, which moves `refname` of `repo` to `new`, said on `ref/` once it has: a push says
    /// the remote-tracking ref it updates.
    pub fn moving(
        e: &Effects,
        repo: &str,
        dir: &Path,
        refname: &str,
        new: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<(), String> {
        let old = spira_config::git_refs::sha_of(dir, refname);
        act()?;
        e.refs.moved(repo, refname, old.as_deref(), new);
        Ok(())
    }

    /// `act`, a fetch or push that may move the remote-tracking ref of `tracking` (`<remote>/<branch>`).
    pub fn fetching<T>(
        refs: &spira_pub::refs::RefBus,
        repo: &str,
        dir: &Path,
        tracking: &str,
        act: impl FnOnce() -> T,
    ) -> T {
        let refname = format!("refs/remotes/{tracking}");
        refs.around(
            repo,
            &refname,
            || spira_config::git_refs::sha_of(dir, &refname),
            act,
        )
    }

    /// The fast-forward of the land ref to the batch's sealed head; non-fast-forward is refused.
    pub fn push(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let reg = registry()?;
        let dir = root(&reg, &s.repo)?;
        let landref = spira_config::repos::landref(&reg, &s.repo)
            .ok_or_else(|| format!("{}: no land ref", s.repo))?;
        match spira_config::repos::ref_remote(&landref, Some(&s.repo)) {
            Some(remote) => {
                let branch = spira_config::repos::ref_branch(&landref);
                moving(
                    e,
                    &s.repo,
                    &dir,
                    &format!("refs/remotes/{remote}/{branch}"),
                    &s.head,
                    || {
                        git(
                            &dir,
                            &["push", &remote, &format!("{}:refs/heads/{branch}", s.head)],
                            Duration::from_secs(55),
                        )
                    },
                )?
            }
            None => {
                git(
                    &dir,
                    &["merge-base", "--is-ancestor", &landref, &s.head],
                    Duration::from_secs(10),
                )
                .map_err(|_| {
                    format!(
                        "{landref} is not an ancestor of {} — non-fast-forward, refused",
                        s.head
                    )
                })?;
                let refname = format!("refs/heads/{landref}");
                moving(e, &s.repo, &dir, &refname, &s.head, || {
                    git(
                        &dir,
                        &["update-ref", &refname, &s.head],
                        Duration::from_secs(10),
                    )
                })?
            }
        };
        Ok("{}".into())
    }

    /// The batch's LANDED on the store, refused unless it is GREEN at that version or already
    /// LANDED, so a land asked again succeeds.
    pub fn land(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        land_on(
            &queue::real::RealLc {
                bin: None,
                client: Some(lc(e)),
            },
            &step(spec)?,
        )
    }

    /// [`land`] through the given store.
    pub fn land_on(lc: &queue::real::RealLc, s: &Step) -> Result<String, String> {
        if let Err((rc, why)) = lc.land_batch(&s.batch, &s.version.to_string(), ACTOR, &s.head) {
            if !lc
                .batch_state(&s.batch)
                .is_some_and(|(state, _)| state == "LANDED")
            {
                return Err(format!(
                    "spira-lc land refused for {} (rc={rc}): {why}",
                    s.batch
                ));
            }
        }
        Ok("{}".into())
    }

    /// A landed member's bead, closed with the landing's reason (`land_close_reason`).
    pub fn close_bead(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let r = lc(e)
            .call_stdin(
                &["close", &s.bead, "--reason-file", "-", "--actor", ACTOR],
                &queue::ops::helpers::land_close_reason(&s.head),
            )
            .map_err(|e| e.to_string())?;
        if r.code != 0 {
            return Err(format!("close {}: {}", s.bead, r.why()));
        }
        Ok("{}".into())
    }

    pub fn pr_close(_: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let dir = root(&registry()?, &s.repo)?;
        let pr = s.pr.ok_or("no PR to close")?.to_string();
        let r = forge_call(&dir, "pr-close", &[&pr], None)?;
        r.ok()
            .then(|| "{}".to_string())
            .ok_or_else(|| format!("pr-close {pr}: {}", r.err.trim()))
    }

    pub fn cancel_runs(_: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let dir = root(&registry()?, &s.repo)?;
        queue::ops::helpers::cancel_branch_runs(&forge()?, &dir, &s.branch, ACTOR)
            .then(|| "{}".to_string())
            .ok_or_else(|| format!("{}: not every run on {} was cancelled", s.repo, s.branch))
    }

    /// The branch's last run, re-run once (`workflow-rerun`); the forge may decide against it.
    pub fn rerun(_: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let dir = root(&registry()?, &s.repo)?;
        let run = forge_call(&dir, "run-id", &[&s.branch], None)?
            .stdout()
            .map(|o| o.trim().to_string())
            .filter(|r| !r.is_empty())
            .ok_or_else(|| format!("no run on {}", s.branch))?;
        let r = forge_call(&dir, "workflow-rerun", &[&run], None)?;
        r.ok()
            .then(|| "{}".to_string())
            .ok_or_else(|| format!("workflow-rerun {run}: {}", r.err.trim()))
    }

    /// The queue's verdict pass on a batcher-owned red, as a unit keyed so `on_ran` matches it.
    pub fn judgement(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        queue_leg_with(e, &s.unit, |bin| super::verdict_leg_argv(bin, &s.repo))
    }

    /// `queue <args>`, as a unit: the queue's own verbs this task has no library entry for.
    fn queue_leg(e: &Effects, key: &str, args: &[&str]) -> Result<String, String> {
        queue_leg_with(e, key, |bin| {
            std::iter::once(bin)
                .chain(args.iter().map(|a| a.to_string()))
                .collect()
        })
    }

    /// [`queue_leg`] with the whole argv built from the binary's path.
    fn queue_leg_with(
        e: &Effects,
        key: &str,
        argv: impl FnOnce(String) -> Vec<String>,
    ) -> Result<String, String> {
        let bin = spira_config::release_env::tool("queue")?;
        start_unit(e, super::NAME, key, argv(bin), vec![], None)
    }

    pub fn eject(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        queue_leg(
            e,
            &format!("eject.{}.{}", s.batch, s.bead),
            &["eject", &s.bead, "--reason", &s.body, &s.repo],
        )
    }

    /// A closed or merged batch PR: the queue's verdict pass reconciles it (`ops/reconcile.rs`).
    pub fn reconcile(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let started = queue_leg(e, &format!("reconcile.{}", s.batch), &["verdict", &s.repo])?;
        if let Err(why) = queue::ops::forge_batch::clear_pending(&e.world.queue_dir, &s.repo) {
            eprintln!("queue.step.reconcile: {} left in place: {why}", s.repo);
        }
        Ok(started)
    }

    pub fn sweep(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        queue_leg(
            e,
            &format!(
                "sweep.{}.{}",
                s.repo,
                s.key.rsplit('/').next().unwrap_or("0")
            ),
            &["batch", "sweep", "--repo", &s.repo],
        )
    }

    /// A bug for the repo's red head, filed over the store's work door.
    pub fn file_bug(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let r = lc(e)
            .call_stdin(
                &[
                    "work",
                    "-",
                    "file",
                    &s.subject,
                    "--for",
                    "builder",
                    "--repo",
                    &s.repo,
                    "--body-file",
                    "-",
                    "--actor",
                    ACTOR,
                ],
                &s.body,
            )
            .map_err(|e| e.to_string())?;
        if r.code != 0 {
            return Err(format!("work file {:?}: {}", s.subject, r.why()));
        }
        Ok(r.out.trim().to_string())
    }

    /// Mail to the session mailbox (`SPIRA_MAIL_SESSION_MAILBOX`), in-process.
    pub fn notify(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        let env = e.mail.as_deref().ok_or("no mail environment configured")?;
        let mailbox = cfg("SPIRA_MAIL_SESSION_MAILBOX")?;
        let args = mail::cmds::SendArgs {
            mailbox: &mailbox,
            from: Some("queue <queue@spira>"),
            subject: &s.subject,
            kind: "note",
            default: "",
            class: "",
            bead: "",
            urgent: false,
            digest: false,
            dry_run: false,
            requested_by: "",
        };
        let bd = mail::bead::BdCli { conn_retries: 1 };
        let body = format!("## Note\nRepository: {}\n{}\n", s.repo, s.body);
        mail::cmds::send(&bd, env, &args, body)
            .map(|o| o.delivered_path.display().to_string())
    }

    /// `queue/<repo>/<subject>`, written whole.
    pub fn record(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let s = step(spec)?;
        if s.subject.is_empty() || s.subject.contains('/') {
            return Err(format!("record: bad file name {:?}", s.subject));
        }
        let dir = e.world.queue_dir.join(&s.repo);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let (tmp, path) = (
            dir.join(format!(".{}.tmp", s.subject)),
            dir.join(&s.subject),
        );
        std::fs::write(&tmp, format!("{}\n", s.body))
            .and_then(|_| std::fs::rename(&tmp, &path))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok("{}".into())
    }
}

#[cfg(test)]
mod due_tests {
    use super::*;

    const NOW: u64 = 5_000_000;

    fn judging(leg_at_ms: u64) -> Carry {
        let rc = RepoCarry {
            state: State::Judging,
            leg: Some("u".into()),
            leg_at_ms,
            batch: Some("b:1".into()),
            ..RepoCarry::default()
        };
        Carry {
            repos: [("spira".to_string(), rc)].into(),
            ..Carry::default()
        }
    }

    #[test_id(tviews4)]
    #[test]
    fn a_judgement_leg_is_looked_at_when_its_cap_runs_out() {
        assert_eq!(
            next_due(&judging(NOW - 1_000), NOW),
            Some(NOW - 1_000 + JUDGEMENT_CAP_MS + 1)
        );
    }

    #[test_id(tc57wiy)]
    #[test]
    fn the_spacing_after_a_leg_arms_no_look() {
        let rc = RepoCarry {
            batch: Some("b:1".into()),
            leg_batch: Some("b:1".into()),
            leg_at_ms: NOW - 1_000,
            ..RepoCarry::default()
        };
        let carry = Carry {
            repos: [("spira".to_string(), rc)].into(),
            ..Carry::default()
        };
        assert_eq!(next_due(&carry, NOW), None);
    }

    #[test_id(tx9au56)]
    #[test]
    fn the_same_batch_is_looked_at_when_the_spacing_after_its_harness_fault_ends() {
        let rc = RepoCarry {
            batch: Some("b:1".into()),
            fault_batch: Some("b:1".into()),
            fault_at_ms: NOW - 2_000,
            ..RepoCarry::default()
        };
        let carry = Carry {
            repos: [("spira".to_string(), rc)].into(),
            ..Carry::default()
        };
        assert_eq!(next_due(&carry, NOW), Some(NOW - 2_000 + CADENCE_MS));
    }

    #[test_id(tfe09hg)]
    #[test]
    fn a_clock_that_has_run_out_asks_for_no_look() {
        assert_eq!(next_due(&judging(NOW - JUDGEMENT_CAP_MS - 10), NOW), None);
        assert_eq!(next_due(&Carry::default(), NOW), None);
    }
}

#[cfg(test)]
mod waits_tests {
    use super::*;

    const T0: u64 = 1_000_000;

    fn snap(repo: Repo) -> Snapshot {
        Snapshot {
            repos: [(
                "pokedumpster".to_string(),
                Repo {
                    mode: "queue".into(),
                    lc_ok: true,
                    ..repo
                },
            )]
            .into(),
            world_running: true,
            batches_on_store: true,
        }
    }

    fn batch(owner: &str, batcher_owned: bool) -> OpenBatch {
        OpenBatch {
            id: "b1".into(),
            version: 2,
            pr: Some(360),
            branch: "queue/b1".into(),
            sealed_head: "h".into(),
            batcher_owned,
            owner: owner.into(),
            ..OpenBatch::default()
        }
    }

    fn waits_of(carry: &Carry) -> Vec<runtime::engine::Wait> {
        waits(&serde_json::to_string(carry).unwrap())
    }

    fn decide_at(carry: &Carry, s: &Snapshot, at: u64) -> (Carry, Vec<Act>) {
        decide_with(&Policy::default(), carry, s, at)
    }

    #[test_id(t31oura)]
    #[test]
    fn a_concierge_claimed_batch_is_a_wait_on_its_owner_that_keeps_its_start() {
        let s = snap(Repo {
            open_batch: Some(batch("concierge", true)),
            pr_state: PrState::Open,
            ..Repo::default()
        });
        let (first, _) = decide_at(&Carry::default(), &s, T0);
        let w = waits_of(&first);
        assert_eq!(w.len(), 1);
        assert_eq!(
            (
                w[0].on.as_str(),
                w[0].id.as_str(),
                w[0].pr,
                w[0].repo.as_deref()
            ),
            ("batch", "b1:2", Some(360), Some("pokedumpster"))
        );
        assert_eq!(
            (w[0].since_ms, w[0].ends_by.as_str()),
            (Some(T0), "owner concierge")
        );
        assert_eq!(
            first.repos["pokedumpster"].waiting.as_ref().unwrap().owner,
            "concierge"
        );
        let (second, _) = decide_at(&first, &s, T0 + 8_000);
        assert_eq!(waits_of(&second)[0].since_ms, Some(T0));
        assert_eq!(first, second);
        assert!(
            kit::commands(&SHAPE, ACTS, EMITS, &first, &second, vec![]).is_empty(),
            "an unchanged wait emits no state event"
        );
    }

    #[test_id(tax1g7l)]
    #[test]
    fn a_wait_that_changes_starts_again_at_the_pass_that_saw_it_change() {
        let pending = snap(Repo {
            open_batch: Some(batch("batcher", true)),
            pr_state: PrState::Open,
            check: Check::Pending,
            ..Repo::default()
        });
        let (first, _) = decide_at(&Carry::default(), &pending, T0);
        let claimed = snap(Repo {
            open_batch: Some(batch("concierge", true)),
            pr_state: PrState::Open,
            check: Check::Pending,
            ..Repo::default()
        });
        let (second, _) = decide_at(&first, &claimed, T0 + 8_000);
        assert_eq!(
            (
                waits_of(&second)[0].on.as_str(),
                waits_of(&second)[0].since_ms
            ),
            ("batch", Some(T0 + 8_000))
        );
        let mut newer = batch("concierge", true);
        newer.version = 3;
        let moved = snap(Repo {
            open_batch: Some(newer),
            pr_state: PrState::Open,
            ..Repo::default()
        });
        assert_eq!(
            waits_of(&decide_at(&second, &moved, T0 + 16_000).0)[0].since_ms,
            Some(T0 + 16_000)
        );
    }

    #[test_id(t3juf8o)]
    #[test]
    fn a_hand_opened_batch_is_a_wait_on_its_owner() {
        let s = snap(Repo {
            open_batch: Some(batch("ryan", false)),
            pr_state: PrState::Open,
            check: Check::Pending,
            ..Repo::default()
        });
        let w = waits_of(&decide_at(&Carry::default(), &s, T0).0);
        assert_eq!(
            (w[0].on.as_str(), w[0].ends_by.as_str()),
            ("batch", "owner ryan")
        );
    }

    #[test_id(t6uhcyq)]
    #[test]
    fn a_pending_check_on_a_batcher_owned_batch_is_a_wait_on_ci() {
        let s = snap(Repo {
            open_batch: Some(batch("batcher", true)),
            pr_state: PrState::Open,
            check: Check::Pending,
            ..Repo::default()
        });
        let w = waits_of(&decide_at(&Carry::default(), &s, T0).0);
        assert_eq!(
            (w[0].on.as_str(), w[0].id.as_str(), w[0].ends_by.as_str()),
            ("check", "b1:2", "CI check conclusion")
        );
    }

    #[test_id(tou60td)]
    #[test]
    fn a_judging_leg_is_a_wait_on_its_unit_since_the_leg_started() {
        let rc = RepoCarry {
            state: State::Judging,
            leg: Some("unit-1".into()),
            leg_at_ms: T0 - 5_000,
            batch: Some("b1:2".into()),
            ..RepoCarry::default()
        };
        let carry = Carry {
            repos: [("pokedumpster".to_string(), rc)].into(),
            ..Carry::default()
        };
        let s = snap(Repo {
            open_batch: Some(batch("batcher", true)),
            pr_state: PrState::Open,
            check: Check::Red,
            ..Repo::default()
        });
        let w = waits_of(&decide_at(&carry, &s, T0).0);
        assert_eq!(
            (
                w[0].on.as_str(),
                w[0].id.as_str(),
                w[0].since_ms,
                w[0].ends_by.as_str()
            ),
            ("unit", "unit-1", Some(T0 - 5_000), "verdict leg unit.ran")
        );
    }

    #[test_id(t9nry21)]
    #[test]
    fn a_pending_publish_record_is_a_wait_on_its_pr() {
        let s = snap(Repo {
            publish_rec: Some(PublishRec {
                pr: 77,
                head: "h".into(),
                branch: "p".into(),
            }),
            publish_check: Check::Pending,
            ..Repo::default()
        });
        let w = waits_of(&decide_at(&Carry::default(), &s, T0).0);
        assert_eq!(
            (w[0].on.as_str(), w[0].pr, w[0].ends_by.as_str()),
            ("pr", Some(77), "publish PR check")
        );
    }

    #[test_id(tu7sm0s)]
    #[test]
    fn no_open_batch_and_no_publish_record_is_no_wait() {
        let s = snap(Repo::default());
        assert!(waits_of(&decide_at(&Carry::default(), &s, T0).0).is_empty());
    }

    #[test_id(twnk3ln)]
    #[test]
    fn a_body_that_does_not_parse_is_named_and_never_a_panic() {
        let w = waits("{not json");
        assert_eq!(
            (w[0].on.as_str(), w[0].id.as_str()),
            ("host", "carry unreadable")
        );
        assert!(waits("").is_empty());
    }

    #[test_id(trt0wau)]
    #[test]
    fn the_acts_state_and_batch_do_not_depend_on_the_wait_the_carry_held() {
        let stale = Waiting {
            on: "check".into(),
            id: "old".into(),
            pr: None,
            owner: String::new(),
            since_ms: 1,
            ends_by: "x".into(),
        };
        let cases = [
            snap(Repo {
                open_batch: Some(batch("concierge", true)),
                pr_state: PrState::Open,
                ..Repo::default()
            }),
            snap(Repo {
                open_batch: Some(batch("batcher", true)),
                pr_state: PrState::Open,
                check: Check::Pending,
                ..Repo::default()
            }),
            snap(Repo {
                open_batch: Some(batch("batcher", true)),
                pr_state: PrState::Open,
                check: Check::Green,
                ..Repo::default()
            }),
            snap(Repo {
                open_batch: Some(batch("batcher", true)),
                pr_state: PrState::Open,
                check: Check::Red,
                ..Repo::default()
            }),
            snap(Repo {
                publish_rec: Some(PublishRec {
                    pr: 7,
                    head: "h".into(),
                    branch: "p".into(),
                }),
                publish_check: Check::Pending,
                ..Repo::default()
            }),
            snap(Repo::default()),
        ];
        let judging = Carry {
            repos: [(
                "pokedumpster".to_string(),
                RepoCarry {
                    state: State::Judging,
                    leg: Some("u".into()),
                    leg_at_ms: T0 - 1,
                    ..RepoCarry::default()
                },
            )]
            .into(),
            ..Carry::default()
        };
        let (a, b) = (
            decide_at(&judging, &cases[3], T0),
            decide_at(
                &Carry {
                    repos: [(
                        "pokedumpster".to_string(),
                        RepoCarry {
                            waiting: Some(stale.clone()),
                            ..judging.repos["pokedumpster"].clone()
                        },
                    )]
                    .into(),
                    ..Carry::default()
                },
                &cases[3],
                T0,
            ),
        );
        assert_eq!(
            (a.1, a.0.repos["pokedumpster"].state),
            (b.1, b.0.repos["pokedumpster"].state)
        );
        for s in &cases {
            let held = Carry {
                repos: [(
                    "pokedumpster".to_string(),
                    RepoCarry {
                        waiting: Some(stale.clone()),
                        ..RepoCarry::default()
                    },
                )]
                .into(),
                ..Carry::default()
            };
            let (with, acts_with) = decide_at(&held, s, T0);
            let (without, acts_without) = decide_at(
                &Carry {
                    repos: [("pokedumpster".to_string(), RepoCarry::default())].into(),
                    ..Carry::default()
                },
                s,
                T0,
            );
            assert_eq!(acts_with, acts_without);
            let (a, b) = (
                with.repos.get("pokedumpster").cloned().unwrap_or_default(),
                without
                    .repos
                    .get("pokedumpster")
                    .cloned()
                    .unwrap_or_default(),
            );
            assert_eq!((a.state, a.batch, a.waiting), (b.state, b.batch, b.waiting));
        }
    }
}
