//! # publish — contract
//!
//! Replaces `spira-publish-prod` (`queue publish-settle`, every 30 min). Pattern P2 of
//! [[scheduler-consolidation-2026-11-03]]. Paths are relative to `spira-releases/current/queue/src/`.
//! For every `queue.local` repo that publishes somewhere, it settles a stale publish PR and opens the
//! next one (`ops/publish.rs:420-461`, `settle_repo` `:463`). The open path, `publish_with`
//! (`ops/publish.rs:20`), is the same one [[queue-step]] runs in-process after each verdict pass
//! (`ops/simple.rs:522`); both callers become this task.
//!
//! **Code vs catalogue.** `release` is not a child: nothing in `ops/publish.rs` runs it (the one
//! `release` hit, `:516`, is a config-key name). There is no long-running leg in the process: the
//! forge's CI is the long leg, and its green/red is settled by [[queue-step]]
//! (`ops/verdict.rs:237`, `:544`), not here. P2 holds because the machine spans ticks (open → CI →
//! rerun → alarm), not because a unit runs; this contract has no `unit.start`.
//!
//! ## Tick
//!
//! - No period. Woken by `queue.step.publish_wanted{repo}` (replacing `ops/simple.rs:522`), by the
//!   pull-request and push kinds of `forge.changed`, by a change under its reads, and at the moment an open PR goes stale.
//! - The forge is read, and its branch fetched, only on `publish_wanted`, a delivery, a land-ref move, a due this
//!   task armed (deferral, no-run bound, retry), in a process that has not read the repo yet, or once a stop under
//!   which it was last read is lifted. Any other wake
//!   decides from the last read, and not at all once that read has been acted on or the record has changed.
//! - Single-flight per repo; today the queue lock (`ops/publish.rs:474`, `lock.rs:142`); a busy lock
//!   is "retry next tick", not a failure (`:477`).
//!
//! ## Observe
//!
//! `publish.observe{repo}` → `Snapshot{mode, publish_mode, unpublished, stopped, publish_rec?, pr: Pr, open_publish_prs, forge_sha, head_sha, divergence, red_marker?, fix_forward_live, round_holds_hypervisor, deferred_ticks}`;
//! `pr`, `open_publish_prs`, `forge_sha` and `divergence` are asked on a forge cause only (Tick), else the last read's:
//!
//! - `mode`, `publish_mode`, `unpublished`, `publish`/`landref`: `Settings` (S10) from `spira_config::repos`
//!   (`real.rs:589-596`), replacing the `bash lib.sh` `Op::Context` fork (`real.rs:515`).
//! - `stopped`: `scoped_stop::stop_for(run, repo, "publish")` (`ops/publish.rs:54`).
//! - `publish_rec`: `queue/<repo>/publish` (`:491-492`); `red_marker`: `queue/<repo>/publish-red` (`:150`).
//! - `pr`: forge `pr-state` + `check-status` → `Pr{Open{ci,behind,tries}|Gone|Unknown}` (`:746-785`;
//!   `real.rs:1367`, `:1376`). `open_publish_prs`: forge `pr-list-open` (`:570`, `real.rs:1343`), asked only when the repo publishes, is not stopped, and has a record or a head ahead of the forge; else empty.
//! - `forge_sha`, `head_sha`: `git fetch` + `rev-parse` (`:97-115`); `divergence`: in-process
//!   `helpers::check_divergence` (`:116`, `ops/helpers.rs:346`).
//! - `fix_forward_live`: today the `Op::BeadLive` bash seam (`:155`, `real.rs:821`) → LcClient `show`.
//! - `round_holds_hypervisor`: the retained `round/` progress (`ops/publish.rs::progress_live`) else the **round/batch projection
//!   (S7b)** — today `round::live_records` + `spira-lc show-batch` per batch (`:710-729`, `real.rs:1622`).
//!
//! ## Decide
//!
//! Pure core exists: `decide(Option<Pr>) -> Settle` (`ops/publish.rs:391`) and `ci_of` (`:378`).
//! The new `decide(carry, snap)` wraps it with the deferral rule (`:506-527`) and the open-path guards
//! (`:39-50`, `:54`, `:89-96`, `:116-138`, `:142-146`, `:150-179`). Carry: `{deferred_ticks}` (today
//! `queue/<repo>/publish-deferred`, `:505`). Fixtures: `tests.rs:3808-3888` (publish-settle) and the
//! `decide` table tests.
//!
//! ### States (per repo)
//!
//! `Idle, Observing, Deferred, Adopting, Opening, Open, Rerun, Alarmed, Superseding, Refused`
//!
//! | state | event | → state | act |
//! |---|---|---|---|
//! | Idle | tick / `publish_wanted` | Observing | `publish.observe` |
//! | Observing | no record, one open publish PR on forge | Adopting | `publish.record` (adopt, `:563-643`) + `publish.pr_close` for older |
//! | Observing | `Settle::Open`, head ≠ forge, ancestor | Opening | `publish.push_branch` |
//! | Observing | `Settle::Open`, `publish_mode=push` | Opening | `publish.push_forge` (direct ff, `:224-245`) |
//! | Observing | head == forge / unpublished / stopped | Idle | — |
//! | Observing | diverged or cannot check | Refused | `publish.notify` (`ops/helpers.rs:346`) |
//! | Observing | the fetch failed | Refused | `publish.notify` only from the second failed fetch running, with the land ref ahead of the last forge tip read; once per message and count |
//! | Observing | red marker on same head, fix-forward live | Idle | — (wait, `:166-174`) |
//! | Observing | `Settle::Rerun` / `Supersede` / `StartCi`, `publish_mode≠push`, round holds hypervisor, inside the deferral span | Deferred | carry `deferred_ticks+1` (the first deferral arms a deadline `SPIRA_PUBLISH_SETTLE_DEFER_MAX` x 900 s out, after which the act runs; a push repo is never deferred; `Open` and `Retire` run at once) |
//! | Observing | `Settle::Wait` / `Parked` | Open / Alarmed | — |
//! | Observing | `Settle::Wait`, CI green | Merging | `publish.settle` (sp-hw3qio) |
//! | Observing | `Settle::Rerun` | Rerun | `publish.rerun` (`:666`); `landing.log` gets `PUBLISH_RERUN` (run, cause, market) when started, `PUBLISH_RERUN_REFUSED` (run, why) when not; a refusal is `effect.failed` and leaves `rerun` unset |
//! | Observing | `Settle::Alarm` | Alarmed | `publish.notify` + `publish.record` (`alarmed=`, `:675-695`) |
//! | Observing | `Settle::Retire` (PR gone) | Observing, then as `Settle::Open` | `publish.retire`, then the open's acts |
//! | Observing | `Settle::Supersede` | Superseding | `publish.cancel_runs`, `publish.pr_close` (`:544-549`) |
//! | Superseding | `effect.succeeded` | Opening | `publish.retire`, `publish.push_branch` |
//! | Opening | push `effect.succeeded` | Opening | `publish.pr_create` |
//! | Opening | `pr_create` succeeded | Open | `publish.record` (`:305`) |
//! | Opening | any `effect.failed` | Refused | — (next tick re-observes) |
//! | Deferred | tick | Observing | — |
//! | Opening / Superseding / Open | none of the state's own acts (`push_branch`, `push_forge`, `pr_create` / `pr_close` / `start_ci`) in flight | Observing | — (its outcome was lost; decided in the same pass, so a PR already created is adopted and a lost push is pushed again) |
//! | Open | `queue.step` settles green/red | Idle | — (owned by [[queue-step]]) |
//! | Adopting | `publish.record` succeeded | Merging | `publish.settle` (sp-hw3qio) |
//! | Adopting | `publish.record` failed / timed out, or tick | Refused / Observing | — (sp-hw3qio) |
//! | Merging | `publish.settle` answered | Idle / Refused | — |
//!
//! **A green PR is this task's to settle (sp-hw3qio).** The ported [[queue-step]] settles batches
//! only; nothing in the scheduler ran queue's `settle_publish`, so a green publish PR waited on a
//! landing pass's `queue verdict` reading its record, and one opened without a record (PR #989:
//! its adoption's record outran a 2 s deadline, and a failed adoption wedged the machine in
//! Adopting) waited for a hand `queue publish-settle`. `publish.settle` is `settle_publish`'s
//! green half; red stays the verdict pass's, which files the fix-forward.
//! | Refused | tick | Observing | — |
//!
//! ## Act
//!
//! | effect | class | deadline | idempotency key | refuses |
//! |---|---|---|---|---|
//! | `publish.observe` | store+forge+git (probe) | 60 s | `repo/tick` | world not RUNNING |
//! | `publish.push_branch` | git | 60 s | `repo/branch/head` (`:251`) | forge not an ancestor of base (`:116-138`) |
//! | `publish.push_forge` | git | 60 s | `repo/forge_branch/head` (`:227`) | non-fast-forward |
//! | `publish.pr_create` | forge | 60 s | `repo/branch` (`:269`, `real.rs:1281`; preflight `real.rs:1262`) | a publish record already open (`:89-96`) |
//! | `publish.pr_close` | forge | 30 s | `repo/pr` (`:549`, `:629`) | — |
//! | `publish.cancel_runs` | forge | 30 s | `repo/branch` (`:544`, `real.rs:782`) | — (best effort) |
//! | `publish.rerun` | forge | 30 s | `repo/run` (`:666`, `real.rs:1410`) | `rerun=` already set (tries ≥ 1) |
//! | `publish.record` | host (queue dir; store later, unverified) | 60 s (an adoption fetches and reads the range's members) | `repo/pr` | — |
//! | `publish.settle` | git+forge | 60 s | `repo/pr/head` | queue lock busy, PR not open, CI not green on the record's branch (waits); non-fast-forward |
//! | `publish.notify` | store (in-process mail) | 5 s | `repo/pr/subject` (`:583`, `:687`, `ops/helpers.rs:298`) | — |
//!
//! PR bodies list member titles: today `timeout bdq show` (`:257`, `real.rs:361`) → LcClient `content`.
//! `czar_ok` (`:464`) forks `czar-fence.sh` only when `SPIRA_RUNE=czar` (`ops/mod.rs:206-216`,
//! `real.rs:962`); never true under the timer, so the task drops it (unverified that no czar path calls it).
//!
//! ## Silence
//!
//! An idle tick (`Settle::Wait`, or nothing to publish) emits only the probe. Today every repo prints
//! `publish-settle <repo>: pr=… -> Wait` each tick (`:534-537`) and `landing_log` lines (`:552-555`, `:309`);
//! those become journal events only on a transition.
//!
//! ## Replaces
//!
//! `spira-publish-prod.service` + `.timer`; the in-process `publish` call in `queue step`
//! (`ops/simple.rs:519-523`). Children: `bash lib.sh` (`real.rs:427`), `timeout spira-lc show-batch`
//! (`real.rs:1622`), `timeout bdq show` (`real.rs:361`), `forge` (`real.rs:1262-1460`), `git fetch/push`
//! (`ops/helpers.rs` `git_push_cmd`, `real.rs:718`), `czar-fence.sh` (`real.rs:962`). Pins:
//! `SPIRA_PUBLISH_SETTLE_DEFER_MAX` (`real.rs:540`), `SPIRA_FORGE`, `SPIRA_QUEUE_DIR`, `SPIRA_RUN`,
//! `SPIRA_MAIL_SESSION_MAILBOX` (`real.rs:531`), `SPIRA_QUEUE_LOCK_WAIT`, the repo registry
//! (`SPIRA_REPO_MAP`, publish forge, publish mode).
//!
//! ## Reverse
//!
//! Release rollback restores `spira-publish-prod.timer`; or `Observe` mode (S4). `queue publish` and
//! `queue publish-settle <repo>` remain operator verbs.
//!

use std::collections::BTreeMap;

use queue::ops::publish as core;
use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::batcher_local::{flying_by_repo, handle_p2, interests, table_step, On, P2};
use super::kit::{self, Act, Shape};
use super::queue_step::admits;
use crate::pr_topics::{self, Told};
use crate::watchers::iso8601;

pub const NAME: &str = "publish";
pub const STREAM: &str = task_kernel::shape::PUBLISH_STREAM;
pub const TICK: EventKindTag = "publish.tick";
pub const STATE: EventKindTag = "publish.state";
/// [`super::queue_step`]'s wake, after a verdict pass on a `queue.local` repo. It lands on
/// queue.step's own stream, so this task's tick is what re-observes.
pub const PUBLISH_WANTED: EventKindTag = super::queue_step::PUBLISH_WANTED;
pub const OBSERVE: &str = "publish.observe";
pub const PUSH_BRANCH: &str = "publish.push_branch";
pub const PUSH_FORGE: &str = "publish.push_forge";
pub const PR_CREATE: &str = "publish.pr_create";
pub const PR_CLOSE: &str = "publish.pr_close";
pub const CANCEL_RUNS: &str = "publish.cancel_runs";
/// The record naming a closed or merged publish PR removed, so the next publish is not mistaken for it.
pub const RETIRE: &str = "publish.retire";
pub const RERUN: &str = "publish.rerun";
pub const RECORD: &str = "publish.record";
pub const NOTIFY: &str = "publish.notify";
/// A green open publish PR merged: the forge branch fast-forwarded to its head (sp-hw3qio).
pub const SETTLE: &str = "publish.settle";
/// A publish PR with no gate run past the bound: its CI started once by dispatch on its branch.
pub const START_CI: &str = "publish.start_ci";
/// Publishes `pr/<repo>/<n>` for a publish PR this task read, stamped `publish`.
pub const PR_TOPIC: &str = "publish.pr_topic";

/// The retry spacing after a failed effect, and the unit of a deferral's span.
pub const CADENCE_MS: u64 = task_kernel::shape::PUBLISH_CADENCE_MS;
/// The least gap between two runs of the task, whatever woke it.
pub const MIN_GAP_MS: u64 = 30_000;
pub const OBSERVE_DEADLINE_MS: u64 = 60_000;
/// Each git message the carry and the note hold, so a verbose failure cannot fill the record.
const FETCH_MESSAGE_CHARS: usize = 2_000;

pub const ACTS: &[(&str, u64)] = &[
    (PUSH_BRANCH, 60_000),
    (PUSH_FORGE, 60_000),
    (PR_CREATE, 60_000),
    (PR_CLOSE, 30_000),
    (CANCEL_RUNS, 30_000),
    (RETIRE, 30_000),
    (RERUN, 30_000),
    (RECORD, 60_000),
    (NOTIFY, 5_000),
    (SETTLE, 60_000),
    (START_CI, 30_000),
    (PR_TOPIC, 10_000),
];
pub const EMITS: &[EventKindTag] = &[];
/// Hand-offs that wake it at once, besides its tick: queue.step wants a publish.
pub const WAKES: &[EventKindTag] = &[PUBLISH_WANTED];
pub const EFFECTS: &[&str] = &[
    OBSERVE,
    PUSH_BRANCH,
    PUSH_FORGE,
    PR_CREATE,
    PR_CLOSE,
    CANCEL_RUNS,
    RETIRE,
    RERUN,
    RECORD,
    NOTIFY,
    SETTLE,
    START_CI,
    PR_TOPIC,
];
pub const KEYS: &[&str] = &[
    "SPIRA_PUBLISH_SETTLE_DEFER_MAX",
    "SPIRA_PUBLISH_NO_RUN_SECS",
    "SPIRA_FORGE",
    "SPIRA_QUEUE_DIR",
    "SPIRA_RUN",
    "SPIRA_MAIL_SESSION_MAILBOX",
    "SPIRA_QUEUE_LOCK_WAIT",
    "SPIRA_REPO_MAP",
];
pub const UNREGISTERED: &[&str] = &[];

pub const SHAPE: Shape = Shape {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    observe: OBSERVE,
    observe_deadline_ms: OBSERVE_DEADLINE_MS,
};

/// The publish PR as the forge reports it (`ops/publish.rs:746-785`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pr {
    Open {
        /// `ci_of`: `pending`, `green`, `red`, `untested`, `no_run`.
        ci: String,
        behind: bool,
        tries: u32,
        /// The failing check names, empty unless `ci` is `red`.
        #[serde(default)]
        fail: String,
    },
    Gone,
    #[default]
    Unknown,
}

impl Pr {
    /// The queue's own reading of this PR.
    fn core(
        &self,
        rec: Option<&PublishRec>,
        observed_at: u64,
        no_run_secs: Option<u64>,
    ) -> core::Pr {
        match self {
            Pr::Open {
                ci, behind, tries, ..
            } => {
                let ci = match ci.as_str() {
                    "untested" => core::Ci::Untested,
                    "no_run" => {
                        let rec = rec.cloned().unwrap_or_default();
                        let since = if rec.ci_started > 0 {
                            rec.ci_started
                        } else {
                            rec.opened
                        };
                        core::Ci::NoRun {
                            past: since > 0
                                && no_run_secs.is_some_and(|bound| {
                                    observed_at.saturating_sub(since) >= bound
                                }),
                            started: rec.ci_started > 0,
                        }
                    }
                    other => core::ci_of(other),
                };
                core::Pr::Open {
                    ci,
                    behind: *behind,
                    tries: u8::try_from(*tries).unwrap_or(u8::MAX),
                }
            }
            Pr::Gone => core::Pr::Gone,
            Pr::Unknown => core::Pr::Unknown,
        }
    }
}

/// `decide(Option<Pr>) -> Settle` (`ops/publish.rs:391`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settle {
    Open,
    Wait,
    Parked,
    Rerun,
    Alarm,
    Retire,
    Supersede,
    StartCi,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishRec {
    pub pr: u64,
    pub head: String,
    pub branch: String,
    pub rerun: bool,
    pub alarmed: bool,
    #[serde(default)]
    pub opened: u64,
    #[serde(default)]
    pub ci_started: u64,
    #[serde(default)]
    pub no_run_paged: bool,
}

/// One `queue.local` repository that publishes somewhere.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub mode: String,
    /// `pr` or `push`.
    pub publish_mode: String,
    pub unpublished: bool,
    pub stopped: bool,
    pub publish_rec: Option<PublishRec>,
    pub pr: Pr,
    /// The forge's `pr-state` word for the record's PR, as read; empty when it was not asked.
    #[serde(default)]
    pub pr_word: String,
    pub open_publish_prs: Vec<u64>,
    pub forge_sha: Option<String>,
    /// Git's own message when the fetch of the forge branch, or the read of it, failed.
    #[serde(default)]
    pub fetch_error: Option<String>,
    /// Beside a `fetch_error`: how far the last forge tip read trails the land ref, or why that could
    /// not be counted.
    #[serde(default)]
    pub trail: Option<Result<Trail, String>>,
    /// No fetch ran: the land ref already is the remote-tracking ref.
    #[serde(default)]
    pub unfetched: bool,
    pub head_sha: String,
    /// `None` when divergence could not be checked; `Some(true)` when the forge is not an ancestor.
    pub diverged: Option<bool>,
    pub red_marker: Option<String>,
    pub fix_forward_live: bool,
    pub round_holds_hypervisor: bool,
    /// The forge did not answer `pr-state`, `check-status` or `pr-list-open`.
    #[serde(default)]
    pub unanswered: bool,
    /// The forge half is the last read's, not asked again.
    #[serde(default)]
    pub kept: bool,
    /// The probe's clock, so `decide` stays pure.
    #[serde(default)]
    pub observed_at: u64,
    /// The effects of this task asked for this repo and not yet answered, as the scheduler holds
    /// them; `None` when the handler could not say.
    #[serde(default)]
    pub in_flight: Option<Vec<String>>,
}

/// Land-ref commits the forge tip lacks (`unpublished::measure_repo`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trail {
    pub count: u64,
    pub oldest_arrival: Option<u64>,
}

/// Consecutive failed fetches of one repo; only a fetch that runs and succeeds ends it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchFailing {
    /// `observed_at` of the first failure.
    pub since: u64,
    pub first: String,
    /// The message and count last mailed; a count of `None` could not be taken.
    #[serde(default)]
    pub noted: Option<(String, Option<u64>)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub repos: BTreeMap<String, Repo>,
    pub world_running: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum State {
    #[default]
    Idle,
    Observing,
    Deferred,
    Adopting,
    Opening,
    Open,
    Rerun,
    Alarmed,
    Superseding,
    Refused,
    /// `publish.settle` is merging a green PR (sp-hw3qio).
    Merging,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Tick,
    PublishWanted,
    AdoptOne,
    OpenAncestor,
    OpenPush,
    NothingToDo,
    DivergedOrUnchecked,
    FetchFailed,
    RedFixForwardLive,
    RoundHoldsHypervisor,
    SettleWait,
    SettleParked,
    SettleRerun,
    SettleAlarm,
    SettleStartCi,
    SettleRetire,
    SettleSupersede,
    EffectSucceeded,
    PushSucceeded,
    PrCreated,
    EffectFailed,
    QueueStepSettled,
    /// `Settle::Wait` on a PR whose CI is green: this task merges it (sp-hw3qio).
    SettleGreen,
    /// The effect the state waits on is no longer in flight: its outcome was lost.
    ActGone,
}

pub static TABLE: &[(State, Trigger, State)] = &[
    (State::Idle, Trigger::Tick, State::Observing),
    (State::Idle, Trigger::PublishWanted, State::Observing),
    (State::Observing, Trigger::AdoptOne, State::Adopting),
    (State::Observing, Trigger::OpenAncestor, State::Opening),
    (State::Observing, Trigger::OpenPush, State::Opening),
    (State::Observing, Trigger::NothingToDo, State::Idle),
    (
        State::Observing,
        Trigger::DivergedOrUnchecked,
        State::Refused,
    ),
    (State::Observing, Trigger::FetchFailed, State::Refused),
    (State::Observing, Trigger::RedFixForwardLive, State::Idle),
    (
        State::Observing,
        Trigger::RoundHoldsHypervisor,
        State::Deferred,
    ),
    (State::Observing, Trigger::SettleWait, State::Open),
    (State::Observing, Trigger::SettleParked, State::Alarmed),
    (State::Observing, Trigger::SettleRerun, State::Rerun),
    (State::Observing, Trigger::SettleAlarm, State::Alarmed),
    (State::Observing, Trigger::SettleStartCi, State::Open),
    (State::Observing, Trigger::SettleRetire, State::Observing),
    (
        State::Observing,
        Trigger::SettleSupersede,
        State::Superseding,
    ),
    (State::Superseding, Trigger::EffectSucceeded, State::Opening),
    (State::Opening, Trigger::PushSucceeded, State::Opening),
    (State::Opening, Trigger::PrCreated, State::Open),
    (State::Opening, Trigger::EffectFailed, State::Refused),
    (State::Deferred, Trigger::Tick, State::Observing),
    (State::Open, Trigger::QueueStepSettled, State::Idle),
    (State::Refused, Trigger::Tick, State::Observing),
    // Not in the contract's table, which gives Adopting, Rerun and Alarmed no exit: the
    // adoption's record lands the PR as open, and the next tick re-observes a rerun or an alarm.
    (State::Adopting, Trigger::EffectSucceeded, State::Open),
    (State::Rerun, Trigger::Tick, State::Observing),
    (State::Alarmed, Trigger::Tick, State::Observing),
    // Nor a failed close (the next tick re-observes), nor the end of a direct push (nothing
    // is left open to settle).
    (State::Superseding, Trigger::EffectFailed, State::Refused),
    (State::Opening, Trigger::EffectSucceeded, State::Idle),
    // sp-hw3qio: a green PR is merged here, an adopted one at once; a failed adoption is retried
    // next tick, and so is an adoption or a merge whose outcome never came back.
    (State::Observing, Trigger::SettleGreen, State::Merging),
    (State::Adopting, Trigger::SettleGreen, State::Merging),
    (State::Adopting, Trigger::EffectFailed, State::Refused),
    (State::Adopting, Trigger::Tick, State::Observing),
    (State::Merging, Trigger::EffectSucceeded, State::Idle),
    (State::Merging, Trigger::EffectFailed, State::Refused),
    (State::Merging, Trigger::Tick, State::Observing),
    (State::Opening, Trigger::ActGone, State::Observing),
    (State::Superseding, Trigger::ActGone, State::Observing),
    (State::Open, Trigger::ActGone, State::Observing),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCarry {
    pub state: State,
    /// Observes that deferred the act since the hold began; non-zero means a span is running.
    pub deferred_ticks: u32,
    /// `observed_at` of the first deferral of this hold; its span runs from here.
    #[serde(default)]
    pub deferred_at: u64,
    /// The head a refusal was last told about: one note per head.
    #[serde(default)]
    pub refused_head: Option<String>,
    #[serde(default)]
    pub fetch_failing: Option<FetchFailing>,
    /// The PR whose unresolved no-run bound was already paged: one note per PR.
    #[serde(default)]
    pub no_run_key_noted: Option<u64>,
    /// The engine time (ms) of the next look a running clock asks for: the spacing between deferrals, or the no-run bound.
    #[serde(default)]
    pub look_at_ms: u64,
    /// The last read has been acted on: only a new one may be acted on again.
    #[serde(default)]
    pub spent: bool,
    /// The engine time (ms) the read is due again after a failed effect or a read the forge did not answer.
    #[serde(default)]
    pub retry_at_ms: u64,
    /// The `pr/<repo>/<n>` states this task has published for the repo's publish PRs.
    #[serde(default)]
    pub told: Told,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub repos: BTreeMap<String, RepoCarry>,
}

/// What the observe probe's input holds beside the carry. Read apart from it: `flatten` cannot read a carry's number-keyed maps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Probe {
    /// Something announced the forge may have changed.
    #[serde(default)]
    pub read: bool,
}

/// Everything one act carries as its input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pub {
    pub repo: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub pr: u64,
    #[serde(default)]
    pub head: String,
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub branch: String,
    /// RECORD: the record's fields to set (`rerun`, `alarmed`), or `adopt`.
    #[serde(default)]
    pub record: BTreeMap<String, String>,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub body: String,
    /// PR_CLOSE: the closed PR's own title, which its `head` (the new one) does not give.
    #[serde(default)]
    pub title: String,
}

impl Pub {
    fn on(repo: &str) -> Pub {
        Pub {
            repo: repo.into(),
            ..Pub::default()
        }
    }

    fn act(&self, effect: &str) -> Act {
        Act::new(effect, self.key.clone())
            .with_input(serde_json::to_string(self).unwrap_or_default())
    }
}

/// The title the publish PR for `head` carries on the forge.
pub fn pr_title(head: &str, repo: &str) -> String {
    format!("publish: {} for {repo}", &head[..head.len().min(12)])
}

/// What `pr_create` answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Created {
    #[serde(default)]
    pub pr: u64,
}

/// The pinned values `decide` reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub defer_max: u32,
    /// `SPIRA_PUBLISH_NO_RUN_SECS`; `None` when the key was not pinned (never defaulted).
    pub no_run_secs: Option<u64>,
}

impl Default for Policy {
    /// The registered default (`spira/conf.d/SPIRA_PUBLISH_SETTLE_DEFER_MAX`).
    fn default() -> Self {
        Policy {
            defer_max: 3,
            no_run_secs: None,
        }
    }
}

impl Policy {
    pub fn pinned(pinned: &BTreeMap<String, String>) -> Policy {
        Policy {
            defer_max: pinned
                .get("SPIRA_PUBLISH_SETTLE_DEFER_MAX")
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(Policy::default().defer_max),
            no_run_secs: pinned
                .get("SPIRA_PUBLISH_NO_RUN_SECS")
                .and_then(|v| v.trim().parse().ok()),
        }
    }
}

pub fn step(state: State, event: Trigger) -> Result<State, String> {
    table_step(NAME, TABLE, state, event)
}

/// The pure core `decide(Option<Pr>) -> Settle`.
pub fn settle(pr: Option<&Pr>) -> Settle {
    settle_with(&Policy::default(), None, 0, pr)
}

/// `settle` for a PR whose record and probe clock say how long it has gone without a run.
pub fn settle_with(
    policy: &Policy,
    rec: Option<&PublishRec>,
    observed_at: u64,
    pr: Option<&Pr>,
) -> Settle {
    match core::decide(pr.map(|pr| pr.core(rec, observed_at, policy.no_run_secs))) {
        core::Settle::Open => Settle::Open,
        core::Settle::Wait => Settle::Wait,
        core::Settle::Parked => Settle::Parked,
        core::Settle::Rerun => Settle::Rerun,
        core::Settle::Alarm => Settle::Alarm,
        core::Settle::Retire => Settle::Retire,
        core::Settle::Supersede => Settle::Supersede,
        core::Settle::StartCi => Settle::StartCi,
    }
}

/// `message` within [`FETCH_MESSAGE_CHARS`], cut from its middle: git names the command first and
/// its `fatal:` line last.
fn clipped(message: &str) -> String {
    let len = message.chars().count();
    if len <= FETCH_MESSAGE_CHARS {
        return message.to_string();
    }
    let head = FETCH_MESSAGE_CHARS / 4;
    let tail = FETCH_MESSAGE_CHARS - head;
    format!(
        "{} [...] {}",
        message.chars().take(head).collect::<String>(),
        message.chars().skip(len - tail).collect::<String>()
    )
}

struct Machine<'a> {
    repo: &'a str,
    rc: RepoCarry,
    acts: Vec<Act>,
    /// Seconds: when the read this pass acts on was made.
    now: u64,
}

impl Machine<'_> {
    fn go(&mut self, on: Trigger) -> bool {
        step(self.rc.state, on).map(|to| self.rc.state = to).is_ok()
    }

    /// The topic of PR `pr` in `state`, unless it was told already.
    fn say(&mut self, pr: u64, state: &str, fail: &str) {
        let said = self.rc.told.say(self.repo, pr, state, "", fail, self.now);
        self.acts
            .extend(said.map(|topics| pr_topics::act(PR_TOPIC, &topics)));
    }

    fn notify(&mut self, pr: u64, subject: String, body: String) {
        self.acts.push(
            Pub {
                key: format!("{}/{pr}/{subject}", self.repo),
                pr,
                subject,
                body,
                ..Pub::on(self.repo)
            }
            .act(NOTIFY),
        );
    }

    /// Pages Ops once per PR that it has no CI run, and sets `no_run_paged` on the record.
    fn page_no_run(&mut self, rec: &PublishRec, idle: u64, act: &str) {
        if rec.no_run_paged {
            return;
        }
        let pr = rec.pr;
        self.notify(
            pr,
            format!("publish PR {pr} for {} has no CI run", self.repo),
            format!(
                "PR {pr} ({}) has had no gate run for {idle}s. Action: {act}.",
                rec.branch
            ),
        );
        self.acts.push(
            Pub {
                pr,
                key: format!("{}/{pr}/no-run-paged", self.repo),
                record: [("no_run_paged".to_string(), "1".to_string())].into(),
                ..Pub::on(self.repo)
            }
            .act(RECORD),
        );
    }

    /// The record's PR as the forge shows it open: its checks' state, and the checks that fail.
    fn say_open(&mut self, r: &Repo) {
        self.now = r.observed_at;
        let Some(rec) = &r.publish_rec else {
            self.rc.told.forget_open_except(0);
            return;
        };
        self.rc.told.forget_open_except(rec.pr);
        if let Pr::Open { ci, fail, .. } = &r.pr {
            self.say(rec.pr, pr_topics::open_state(ci), fail);
        }
    }

    /// The state waits on an act's outcome and the scheduler holds none of its acts in flight:
    /// the request died with a restart, and no outcome will come.
    fn act_gone(&self, r: &Repo) -> bool {
        let own: &[&str] = match self.rc.state {
            State::Opening => &[PUSH_BRANCH, PUSH_FORGE, PR_CREATE],
            State::Superseding => &[PR_CLOSE],
            State::Open => &[START_CI],
            _ => return false,
        };
        r.in_flight
            .as_ref()
            .is_some_and(|f| !f.iter().any(|e| own.contains(&e.as_str())))
    }

    /// Mails a fetch that has now failed twice running with commits left unpublished, once per
    /// distinct message and count. A kept read repeats a fetch already counted. A count that cannot
    /// be taken is mailed too: it is not a count of zero.
    fn fetch_episode(&mut self, r: &Repo) {
        if r.mode != "queue.local" || r.unpublished || r.stopped {
            return;
        }
        let Some(why) = &r.fetch_error else {
            if !r.unfetched {
                self.rc.fetch_failing = None;
            }
            return;
        };
        if r.kept {
            return;
        }
        let why = clipped(why);
        let Some(episode) = &mut self.rc.fetch_failing else {
            self.rc.fetch_failing = Some(FetchFailing {
                since: r.observed_at,
                first: why,
                noted: None,
            });
            return;
        };
        let trail = r
            .trail
            .clone()
            .unwrap_or_else(|| Err("the probe did not count it".into()));
        let count = trail.as_ref().ok().map(|t| t.count);
        let fact = (why.clone(), count);
        if count == Some(0) || episode.noted.as_ref() == Some(&fact) {
            return;
        }
        episode.noted = Some(fact);
        let behind = match trail {
            Ok(t) => format!(
                "{} commit(s) on the land ref are not on the last forge tip read; the oldest arrived {}.",
                t.count,
                t.oldest_arrival
                    .map_or_else(|| "at an unknown time".to_string(), iso8601)
            ),
            Err(e) => format!("The unpublished commits could not be counted: {e}"),
        };
        let body = format!(
            "{behind}\nThe fetch has failed since {}.\nFirst failure: {}\nLatest failure: {why}",
            iso8601(episode.since),
            episode.first
        );
        self.acts.push(
            Pub {
                key: format!("{}/fetch/{}", self.repo, r.observed_at),
                subject: format!("publish fetch failed for {}", self.repo),
                body,
                ..Pub::on(self.repo)
            }
            .act(NOTIFY),
        );
    }

    fn observe(&mut self, policy: &Policy, r: &Repo) {
        self.fetch_episode(r);
        self.say_open(r);
        // Adopting and Merging too: both acts are idempotent, and one whose outcome was lost
        // (a restart, a deadline) must not hold the repo forever (sp-hw3qio).
        if self.act_gone(r) {
            self.go(Trigger::ActGone);
        } else if !matches!(
            self.rc.state,
            State::Idle
                | State::Deferred
                | State::Refused
                | State::Rerun
                | State::Alarmed
                | State::Adopting
                | State::Merging
        ) {
            return;
        }
        self.go(Trigger::Tick);
        let rec = r.publish_rec.as_ref();
        // `:39-50`, `:54`: a repo that does not publish, or whose publish lane is stopped.
        if r.mode != "queue.local" || r.unpublished || r.stopped {
            self.go(Trigger::NothingToDo);
            return;
        }
        if r.fetch_error.is_some() {
            self.go(Trigger::FetchFailed);
            return;
        }
        // `:563-643`: no record, but publish PRs open on the forge: adopt the newest, close the rest.
        if rec.is_none() && !r.open_publish_prs.is_empty() {
            self.go(Trigger::AdoptOne);
            let newest = r.open_publish_prs.iter().copied().max().unwrap_or_default();
            self.acts.push(
                Pub {
                    pr: newest,
                    key: format!("{}/{newest}", self.repo),
                    record: [("adopt".to_string(), newest.to_string())].into(),
                    ..Pub::on(self.repo)
                }
                .act(RECORD),
            );
            for older in r.open_publish_prs.iter().copied().filter(|p| *p != newest) {
                self.acts.push(
                    Pub {
                        pr: older,
                        key: format!("{}/{older}", self.repo),
                        ..Pub::on(self.repo)
                    }
                    .act(PR_CLOSE),
                );
            }
            return;
        }
        if rec.is_none() && r.forge_sha.as_deref() == Some(r.head_sha.as_str()) {
            self.go(Trigger::NothingToDo);
            return;
        }
        // `:166-174`: red on this very head with its fix-forward live: wait for the fix.
        if r.red_marker.as_deref() == Some(r.head_sha.as_str()) && r.fix_forward_live {
            self.go(Trigger::RedFixForwardLive);
            return;
        }
        let act = settle_with(policy, rec, r.observed_at, rec.map(|_| &r.pr));
        // `:506-527`: a rerun, a supersede or a CI start waits behind a round on the hypervisor.
        if matches!(act, Settle::Rerun | Settle::Supersede | Settle::StartCi)
            && r.round_holds_hypervisor
            && r.publish_mode != "push"
            && deferral_open(policy, &self.rc, r.observed_at)
        {
            self.go(Trigger::RoundHoldsHypervisor);
            if self.rc.deferred_ticks == 0 {
                self.rc.deferred_at = r.observed_at;
            }
            self.rc.deferred_ticks += 1;
            return;
        }
        self.rc.deferred_ticks = 0;
        self.rc.deferred_at = 0;
        let pr = rec.map_or(0, |rec| rec.pr);
        match act {
            Settle::Open => self.open(r),
            Settle::Wait if matches!(&r.pr, Pr::Open { ci, .. } if ci == "green") => {
                // queue's `settle_publish`, green half: nothing else in the scheduler runs it.
                self.go(Trigger::SettleGreen);
                let rec = rec.cloned().unwrap_or_default();
                self.settle(rec.pr, &rec.head, &rec.branch);
            }
            Settle::Wait => {
                if policy.no_run_secs.is_none()
                    && matches!(&r.pr, Pr::Open { ci, .. } if ci == "no_run")
                    && self.rc.no_run_key_noted != Some(pr)
                {
                    self.rc.no_run_key_noted = Some(pr);
                    self.notify(
                        pr,
                        format!(
                            "publish PR {pr} for {} cannot be checked for a missing CI run",
                            self.repo
                        ),
                        "SPIRA_PUBLISH_NO_RUN_SECS does not resolve; the PR is left waiting."
                            .to_string(),
                    );
                }
                // Pending, or red: the verdict pass files a red's fix-forward.
                self.go(Trigger::SettleWait);
                self.go(Trigger::QueueStepSettled);
            }
            Settle::Parked => {
                self.go(Trigger::SettleParked);
            }
            Settle::Rerun => {
                self.go(Trigger::SettleRerun);
                let branch = rec.map(|r| r.branch.clone()).unwrap_or_default();
                self.acts.push(
                    Pub {
                        pr,
                        branch,
                        key: format!("{}/{pr}", self.repo),
                        record: [("rerun".to_string(), "1".to_string())].into(),
                        ..Pub::on(self.repo)
                    }
                    .act(RERUN),
                );
            }
            Settle::Alarm => {
                self.go(Trigger::SettleAlarm);
                self.notify(pr, format!("publish PR {pr} for {} untested twice", self.repo), format!("CI never tested {} after one re-run; the record is parked until a hand moves it.", r.head_sha));
                self.acts.push(
                    Pub {
                        pr,
                        key: format!("{}/{pr}", self.repo),
                        record: [("alarmed".to_string(), "1".to_string())].into(),
                        ..Pub::on(self.repo)
                    }
                    .act(RECORD),
                );
            }
            Settle::StartCi => {
                self.go(Trigger::SettleStartCi);
                let rec = rec.cloned().unwrap_or_default();
                self.acts.push(
                    Pub {
                        pr,
                        branch: rec.branch.clone(),
                        key: format!("{}/{pr}", self.repo),
                        record: [("ci_started".to_string(), r.observed_at.to_string())].into(),
                        ..Pub::on(self.repo)
                    }
                    .act(START_CI),
                );
                let idle = r.observed_at.saturating_sub(rec.opened);
                self.page_no_run(&rec, idle, "CI started by dispatch");
            }
            Settle::Retire => {
                self.go(Trigger::SettleRetire);
                if rec.is_some() {
                    match r.pr_word.as_str() {
                        "MERGED" => self.say(pr, pr_topics::MERGED, ""),
                        "CLOSED" => self.say(pr, pr_topics::CLOSED, ""),
                        _ => {}
                    }
                }
                self.retire(pr, "Retire");
                self.open(r);
            }
            Settle::Supersede => {
                self.go(Trigger::SettleSupersede);
                if let (Some(rec), Pr::Open { ci, .. }) = (rec, &r.pr) {
                    if ci == "no_run" {
                        self.page_no_run(
                            rec,
                            r.observed_at.saturating_sub(rec.opened),
                            &format!("superseded for {}", r.head_sha),
                        );
                    }
                }
                let branch = rec.map(|r| r.branch.clone()).unwrap_or_default();
                self.acts.push(
                    Pub {
                        pr,
                        branch: branch.clone(),
                        key: format!("{}/{branch}", self.repo),
                        ..Pub::on(self.repo)
                    }
                    .act(CANCEL_RUNS),
                );
                let title = rec
                    .map(|rec| pr_title(&rec.head, self.repo))
                    .unwrap_or_default();
                self.acts.push(
                    Pub {
                        pr,
                        branch,
                        head: r.head_sha.clone(),
                        base: r.forge_sha.clone().unwrap_or_default(),
                        title,
                        key: format!("{}/{pr}", self.repo),
                        ..Pub::on(self.repo)
                    }
                    .act(PR_CLOSE),
                );
            }
        }
    }

    /// `publish.retire` for PR `pr`; `action` is the word the landing log carries.
    fn retire(&mut self, pr: u64, action: &str) {
        self.acts.push(
            Pub {
                pr,
                subject: action.into(),
                key: format!("{}/{pr}/retire", self.repo),
                ..Pub::on(self.repo)
            }
            .act(RETIRE),
        );
    }

    /// `publish.settle` for PR `pr` at `head`: the act reads the PR's state and CI again, so it
    /// merges only a PR that is green when it runs.
    fn settle(&mut self, pr: u64, head: &str, branch: &str) {
        self.acts.push(
            Pub {
                pr,
                head: head.into(),
                branch: branch.into(),
                key: format!("{}/{pr}/{head}", self.repo),
                ..Pub::on(self.repo)
            }
            .act(SETTLE),
        );
    }

    /// `Settle::Open`: guard the push (`:116-138`), then publish by PR or by fast-forward.
    fn open(&mut self, r: &Repo) {
        if r.forge_sha.as_deref() == Some(r.head_sha.as_str()) {
            self.go(Trigger::NothingToDo);
            return;
        }
        if r.diverged != Some(false) {
            self.go(Trigger::DivergedOrUnchecked);
            if self.rc.refused_head.as_deref() != Some(r.head_sha.as_str()) {
                self.rc.refused_head = Some(r.head_sha.clone());
                let why = if r.diverged.is_none() {
                    "divergence could not be checked"
                } else {
                    "the forge branch is not an ancestor of the local head"
                };
                self.notify(
                    0,
                    format!("publish refused for {}", self.repo),
                    format!(
                        "{why} ({} vs {}); nothing was pushed.",
                        r.forge_sha.clone().unwrap_or_default(),
                        r.head_sha
                    ),
                );
            }
            return;
        }
        self.rc.refused_head = None;
        let at = Pub {
            head: r.head_sha.clone(),
            base: r.forge_sha.clone().unwrap_or_default(),
            ..Pub::on(self.repo)
        };
        if r.publish_mode == "push" {
            self.go(Trigger::OpenPush);
            self.acts.push(
                Pub {
                    key: format!("{}/forge/{}", self.repo, r.head_sha),
                    ..at
                }
                .act(PUSH_FORGE),
            );
        } else {
            self.go(Trigger::OpenAncestor);
            self.acts.push(
                Pub {
                    key: format!("{}/branch/{}", self.repo, r.head_sha),
                    ..at
                }
                .act(PUSH_BRANCH),
            );
        }
    }

    fn outcome(&mut self, effect: &str, ok: bool, body: &str, p: &Pub) {
        if ok && effect == PR_CLOSE && !p.title.is_empty() {
            self.say(p.pr, pr_topics::CLOSED, "");
        }
        match (self.rc.state, effect, ok) {
            // Not a failed act: the next observe finds it gone from flight and drives it again.
            _ if !ok && body == runtime::engine::LOST_AT_RESTART => {}
            (State::Adopting, RECORD, true) => {
                // The adopted PR may already be green (PR #989 was, for 16 h): settle it now.
                self.go(Trigger::SettleGreen);
                self.settle(p.pr, &p.head, &p.branch);
            }
            (State::Adopting, RECORD, false) => {
                self.go(Trigger::EffectFailed);
            }
            (State::Merging, SETTLE, ok) => {
                self.go(if ok {
                    Trigger::EffectSucceeded
                } else {
                    Trigger::EffectFailed
                });
                if !ok {
                    self.notify(
                        p.pr,
                        format!("publish PR {} for {} green but not merged", p.pr, self.repo),
                        body.trim().to_string(),
                    );
                } else if serde_json::from_str::<edge::Settled>(body).is_ok_and(|s| s.settled) {
                    self.say(p.pr, pr_topics::MERGED, "");
                }
            }
            (State::Superseding, PR_CLOSE, true) => {
                self.go(Trigger::EffectSucceeded);
                self.retire(p.pr, "Supersede");
                self.acts.push(
                    Pub {
                        key: format!("{}/branch/{}", self.repo, p.head),
                        ..p.clone()
                    }
                    .act(PUSH_BRANCH),
                );
            }
            (State::Superseding, PR_CLOSE, false) => {
                self.go(Trigger::EffectFailed);
            }
            (State::Opening, PUSH_BRANCH, true) => {
                self.go(Trigger::PushSucceeded);
                let branch: Pub = serde_json::from_str(body).unwrap_or_default();
                self.acts.push(
                    Pub {
                        branch: branch.branch,
                        key: format!("{}/{}", self.repo, p.head),
                        ..p.clone()
                    }
                    .act(PR_CREATE),
                );
            }
            (State::Opening, PR_CREATE, true) => {
                let c: Created = serde_json::from_str(body).unwrap_or_default();
                self.go(Trigger::PrCreated);
                self.say(c.pr, pr_topics::OPENED, "");
                self.acts.push(
                    Pub {
                        pr: c.pr,
                        key: format!("{}/{}", self.repo, c.pr),
                        ..p.clone()
                    }
                    .act(RECORD),
                );
                // The opened PR's CI is queue.step's to settle.
                self.go(Trigger::QueueStepSettled);
            }
            (State::Opening, PUSH_FORGE, true) => {
                self.go(Trigger::EffectSucceeded);
            }
            (_, RETIRE, false) => {
                self.notify(
                    p.pr,
                    format!("publish PR {} for {} not retired", p.pr, self.repo),
                    body.trim().to_string(),
                );
            }
            (State::Opening, PUSH_BRANCH | PUSH_FORGE | PR_CREATE, false) => {
                self.go(Trigger::EffectFailed);
                self.notify(
                    p.pr,
                    format!(
                        "publish {} failed for {}",
                        effect.trim_start_matches("publish."),
                        self.repo
                    ),
                    body.trim().to_string(),
                );
            }
            _ => {}
        }
    }
}

/// Seconds a deferral lasts from the first one: the give-up moment, whatever wakes the task before it.
fn deferral_s(policy: &Policy) -> u64 {
    u64::from(policy.defer_max) * (CADENCE_MS / 2000)
}

/// Whether a round on the hypervisor may still hold the act back: no deferral yet, or the first one is younger than its span.
fn deferral_open(policy: &Policy, rc: &RepoCarry, observed_at: u64) -> bool {
    policy.defer_max > 0
        && (rc.deferred_ticks == 0 || observed_at < rc.deferred_at + deferral_s(policy))
}

/// Seconds from `r.observed_at` until a moment this repo has armed passes: the end of a deferral, or a CI run that is still missing passing its bound.
pub fn look_in_s(policy: &Policy, rc: &RepoCarry, r: &Repo) -> Option<u64> {
    let deferral = (rc.state == State::Deferred && rc.deferred_ticks > 0)
        .then(|| (rc.deferred_at + deferral_s(policy)).saturating_sub(r.observed_at))
        .filter(|left| *left > 0);
    let stale = r
        .publish_rec
        .as_ref()
        .zip(policy.no_run_secs)
        .and_then(|(rec, bound)| {
            let waiting_on_no_run = matches!(&r.pr, Pr::Open { ci, .. } if ci == "no_run");
            let since = if rec.ci_started > 0 {
                rec.ci_started
            } else {
                rec.opened
            };
            (waiting_on_no_run && since > 0)
                .then(|| (since + bound).saturating_sub(r.observed_at))
                .filter(|left| *left > 0)
        });
    [deferral, stale].into_iter().flatten().min()
}

/// The first look or retry a carry asks for after `now_ms`.
pub fn next_due(carry: &Carry, now_ms: u64) -> Option<u64> {
    carry
        .repos
        .values()
        .flat_map(|rc| [rc.look_at_ms, rc.retry_at_ms])
        .filter(|at| *at > now_ms)
        .min()
}

/// Whether this wake is a cause to read the forge. A land-ref move and a process's first read are the probe's to see.
fn reads_the_forge(ctx: &Ctx, carry: &Carry, ev: &Event) -> bool {
    let due = |at: u64| at != 0 && at <= ev.at;
    ev.kind.tag == PUBLISH_WANTED
        || ctx
            .delivered()
            .iter()
            .any(|d| d.starts_with(runtime::engine::FORGE_KIND_PREFIX))
        || carry
            .repos
            .values()
            .any(|rc| due(rc.look_at_ms) || due(rc.retry_at_ms))
}

fn store(carry: &mut Carry, repo: &str, rc: RepoCarry) {
    if rc == RepoCarry::default() {
        carry.repos.remove(repo);
    } else {
        carry.repos.insert(repo.to_string(), rc);
    }
}

/// The per-repo decision: the open-path guards, the deferral rule, then `settle`.
pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    decide_with(&Policy::default(), carry, snap)
}

pub fn decide_with(policy: &Policy, carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    let (mut next, mut acts) = (carry.clone(), vec![]);
    if !snap.world_running {
        // A new read is not the one that was acted on, halted or not.
        for (name, _) in snap.repos.iter().filter(|(_, r)| !r.kept) {
            if let Some(rc) = next.repos.get_mut(name) {
                rc.spent = false;
            }
        }
        return (next, acts);
    }
    for (name, repo) in &snap.repos {
        let mut m = Machine {
            repo: name,
            rc: carry.repos.get(name).cloned().unwrap_or_default(),
            acts: vec![],
            now: 0,
        };
        if repo.kept && m.rc.spent {
            continue;
        }
        m.observe(policy, repo);
        m.rc.spent = m
            .acts
            .iter()
            .any(|a| !matches!(a.effect.as_str(), NOTIFY | PR_TOPIC));
        let before = next.clone();
        store(&mut next, name, m.rc);
        if !carry.repos.contains_key(name) && !admits(&next) {
            next = before;
            continue;
        }
        acts.extend(m.acts);
    }
    (next, acts)
}

/// `at_secs` is when the outcome came.
pub fn on_outcome(
    carry: &Carry,
    effect: &str,
    ok: bool,
    body: &str,
    p: &Pub,
    at_secs: u64,
) -> (Carry, Vec<Act>) {
    let mut next = carry.clone();
    let mut m = Machine {
        repo: &p.repo,
        rc: carry.repos.get(&p.repo).cloned().unwrap_or_default(),
        acts: vec![],
        now: at_secs,
    };
    m.outcome(effect, ok, body, p);
    let acts = m.acts;
    store(&mut next, &p.repo, m.rc);
    (next, acts)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Publish {
    pub pinned: BTreeMap<String, String>,
    pub policy: Policy,
    interests: Vec<EventKindTag>,
}

impl Publish {
    pub fn new(pinned: BTreeMap<String, String>) -> Self {
        Publish {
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
        ("publish/boot", STREAM, EventKind::new(TICK, ""))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Map {
    name: "repos",
    drop: &[],
}];

impl Handler for Publish {
    fn interests(&self) -> &[EventKindTag] {
        &self.interests
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let observed = |carry: &Carry, body: &str| {
            serde_json::from_str::<Snapshot>(body).ok().map(|mut snap| {
                let mut flying = flying_by_repo(view, &ev.stream, |input| {
                    serde_json::from_str::<Pub>(input)
                        .ok()
                        .map(|p| p.repo)
                        .filter(|r| !r.is_empty())
                });
                for (name, repo) in &mut snap.repos {
                    repo.in_flight = Some(flying.remove(name).unwrap_or_default());
                }
                let (mut next, acts) = decide_with(&self.policy, carry, &snap);
                for (name, repo) in &snap.repos {
                    let mut rc = next.repos.get(name).cloned().unwrap_or_default();
                    rc.look_at_ms =
                        look_in_s(&self.policy, &rc, repo).map_or(0, |s| ev.at + s * 1000);
                    if !repo.kept {
                        let unanswered = repo.unanswered || repo.fetch_error.is_some();
                        rc.retry_at_ms = if unanswered { ev.at + CADENCE_MS } else { 0 };
                    }
                    store(&mut next, name, rc);
                }
                // A repo no longer registered must not leave a due that has passed behind.
                if !snap.repos.is_empty() && snap.repos.values().all(|r| !r.kept) {
                    for (name, mut rc) in next
                        .repos
                        .clone()
                        .into_iter()
                        .filter(|(name, _)| !snap.repos.contains_key(name))
                    {
                        (rc.look_at_ms, rc.retry_at_ms) = (0, 0);
                        store(&mut next, &name, rc);
                    }
                }
                (next, acts)
            })
        };
        let outcome = |carry: &Carry, effect: &str, ok: bool, body: &str, input: &str| {
            match serde_json::from_str::<Pub>(input) {
                Ok(p) => {
                    let (mut next, acts) = on_outcome(carry, effect, ok, body, &p, ev.at / 1000);
                    let busy = effect == SETTLE
                        && ok
                        && serde_json::from_str::<edge::Settled>(body).is_ok_and(|s| s.busy);
                    let failed = !ok && body != runtime::engine::LOST_AT_RESTART;
                    if busy || failed {
                        let mut rc = next.repos.get(&p.repo).cloned().unwrap_or_default();
                        // A busy queue lock has no event of its own, and is soon free.
                        rc.retry_at_ms = ev.at + if busy { MIN_GAP_MS } else { CADENCE_MS };
                        store(&mut next, &p.repo, rc);
                    }
                    (next, acts)
                }
                Err(_) => (carry.clone(), vec![]),
            }
        };
        // Publish starts no unit leg, so no `unit.ran` is its own.
        let ran = |_: &Carry, _: &runtime::units::UnitRan| None;
        let mut out = handle_p2(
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
                legs: |_: &Carry| vec![],
                due: next_due,
            },
        );
        for cmd in &mut out {
            let Command::Probe(spec) = cmd else { continue };
            if spec.name != OBSERVE {
                continue;
            }
            if let Ok(mut input) = serde_json::from_str::<serde_json::Value>(&spec.input) {
                input["read"] = reads_the_forge(ctx, &kit::carry(&SHAPE, view), ev).into();
                spec.input = input.to_string();
            }
        }
        out
    }
}

/// The runners: git as a child through the Proc port, forge verbs through `forge::client`, the
/// record in the queue directory, mail in-process; the shared plumbing is queue.step's.
pub mod edge {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use super::super::queue_step::edge::{
        forge, forge_call, git, moving, queue_kv, registry, root,
    };
    use super::{Created, Pr, Probe, Pub, PublishRec, Repo, Snapshot, Trail};
    use crate::{EffectSpec, Effects};

    fn input(spec: &EffectSpec) -> Result<Pub, String> {
        serde_json::from_str(&spec.input).map_err(|e| format!("{}: bad input: {e}", spec.name))
    }

    fn json<T: serde::Serialize>(v: &T) -> Result<String, String> {
        serde_json::to_string(v).map_err(|e| e.to_string())
    }

    /// The remote and branch a repo publishes to (`spira_publish_forge`), or why it does not.
    fn target(reg: &spira_config::repos::Registry, repo: &str) -> Result<(String, String), String> {
        spira_config::repos::publish_forge(reg, repo, &BTreeMap::new())
            .ok_or_else(|| format!("{repo} publishes nowhere"))
    }

    /// A record's fields as the probe reads them; `None` for one without a PR number.
    pub fn publish_rec(kv: &BTreeMap<String, String>) -> Option<PublishRec> {
        let n = |k: &str| kv.get(k).and_then(|v| v.parse().ok()).unwrap_or(0);
        Some(PublishRec {
            pr: kv.get("pr")?.trim_start_matches('#').parse().ok()?,
            head: kv.get("head").cloned().unwrap_or_default(),
            branch: kv.get("branch").cloned().unwrap_or_default(),
            rerun: kv.get("rerun").is_some_and(|v| v == "1"),
            alarmed: kv.get("alarmed").is_some_and(|v| v == "1"),
            opened: n("opened"),
            ci_started: n("ci_started"),
            no_run_paged: kv.get("no_run_paged").is_some(),
        })
    }

    /// The probe's word for a `check-status` answer.
    pub fn ci_label(status: &str) -> &'static str {
        match queue::ops::verdict::normalize_status(status.lines().next().unwrap_or("").trim()) {
            "harness_fault" => "untested",
            "green" => "green",
            "red" => "red",
            _ if status.lines().any(|l| l.starts_with("no-run: ")) => "no_run",
            _ => "pending",
        }
    }

    /// Whether the decision can use the forge's open publish PRs: only a publishing,
    /// unstopped repo with a record, or with a head the forge lacks, reads them.
    pub fn asks_open_prs(
        has_target: bool,
        stopped: bool,
        has_record: bool,
        at_forge: bool,
    ) -> bool {
        has_target && !stopped && (has_record || !at_forge)
    }

    /// What the forge last answered about one repo, and the local head and record it was asked for.
    #[derive(Clone, Debug, Default)]
    pub struct Seen {
        head_sha: String,
        rec_pr: Option<u64>,
        forge_sha: Option<String>,
        fetch_error: Option<String>,
        trail: Option<Result<Trail, String>>,
        diverged: Option<bool>,
        pr: Pr,
        pr_word: String,
        open_publish_prs: Vec<u64>,
        unanswered: bool,
        /// A stopped lane's read skips the open PRs, so it does not serve the lane once released.
        stopped: bool,
    }

    /// The last read of each repo, in this process only: a restart reads again.
    pub type Kept = std::sync::Mutex<BTreeMap<String, Seen>>;

    /// The publish task's fetch of one branch of a forge remote.
    pub fn fetch_forge(
        (refs, name): (&spira_pub::refs::RefBus, &str),
        dir: &std::path::Path,
        remote: &str,
        branch: &str,
        deadline: Duration,
    ) -> Result<String, String> {
        crate::tasks::a::queue_step::edge::fetching(
            refs,
            name,
            dir,
            &format!("{remote}/{branch}"),
            || git(dir, &["fetch", "--quiet", remote, branch], deadline),
        )
    }

    /// How far the tracking ref, the last forge tip read, trails the land ref.
    fn trail(
        dir: &std::path::Path,
        landref: &str,
        (remote, branch): &(String, String),
    ) -> Result<Trail, String> {
        crate::unpublished::measure_repo(
            std::path::Path::new("git"),
            dir,
            landref,
            remote,
            branch,
            spira_config::vtime::now_epoch(),
        )
        .map(|m| Trail {
            count: m.count,
            oldest_arrival: m.oldest_arrival,
        })
    }

    /// The remote half of the probe: the fetch of the forge branch and the forge's PRs.
    fn read(
        (refs, name): (&spira_pub::refs::RefBus, &str),
        dir: &std::path::Path,
        target: Option<&(String, String)>,
        (landref, head_sha): (&str, &str),
        at_forge: bool,
        stopped: bool,
        rec: Option<&PublishRec>,
    ) -> Result<Seen, String> {
        let forged = target.map(|(remote, branch)| {
            if at_forge {
                return Ok(head_sha.to_string());
            }
            fetch_forge((refs, name), dir, remote, branch, Duration::from_secs(30))?;
            git(
                dir,
                &["rev-parse", &format!("{remote}/{branch}")],
                Duration::from_secs(10),
            )
        });
        let (forge_sha, fetch_error) = match forged {
            Some(Ok(sha)) => (Some(sha), None),
            Some(Err(why)) => (None, Some(why)),
            None => (None, None),
        };
        let trail = target
            .filter(|_| fetch_error.is_some())
            .map(|t| trail(dir, landref, t));
        let diverged = forge_sha.as_ref().map(|f| {
            !at_forge
                && git(
                    dir,
                    &["merge-base", "--is-ancestor", f, head_sha],
                    Duration::from_secs(10),
                )
                .is_err()
        });
        let (mut pr_word, mut unanswered) = (String::new(), false);
        let mut answer = |reply: forge::client::Reply| {
            let out = reply.stdout();
            unanswered |= out.is_none();
            out
        };
        let pr = match rec {
            None => Pr::Unknown,
            Some(rec) => {
                let n = rec.pr.to_string();
                match answer(forge_call(dir, "pr-state", &[&n], None)?)
                    .map(|s| s.trim().to_ascii_uppercase())
                {
                    Some(s) if s == "OPEN" => {
                        let status =
                            answer(forge_call(dir, "check-status", &[&n, &rec.branch], None)?)
                                .unwrap_or_default();
                        let ci = ci_label(&status);
                        Pr::Open {
                            ci: ci.into(),
                            behind: rec.head != head_sha,
                            tries: u32::from(rec.rerun) + u32::from(rec.alarmed),
                            fail: if ci == "red" {
                                queue::ops::verdict::red_suites_csv(&status)
                            } else {
                                String::new()
                            },
                        }
                    }
                    Some(word) => {
                        pr_word = word;
                        Pr::Gone
                    }
                    None => Pr::Unknown,
                }
            }
        };
        let open_publish_prs = if !asks_open_prs(target.is_some(), stopped, rec.is_some(), at_forge)
        {
            Vec::new()
        } else {
            answer(forge_call(dir, "pr-list-open", &[], None)?)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.split_once(' '))
                .filter(|(_, b)| b.starts_with("spira/publish/"))
                .filter_map(|(n, _)| n.trim_start_matches('#').parse().ok())
                .collect()
        };
        Ok(Seen {
            head_sha: head_sha.to_string(),
            rec_pr: rec.map(|r| r.pr),
            forge_sha,
            fetch_error,
            trail,
            diverged,
            pr,
            pr_word,
            open_publish_prs,
            unanswered,
            stopped,
        })
    }

    /// The probe: per `queue.local` repo, its record, its PR on the forge, the two heads and
    /// whether a round holds the hypervisor. The forge is asked on `read`, for a land ref that
    /// moved and for a repo not read yet; a repo with nothing new to decide from is left out.
    pub fn observe(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let carry: super::Carry = serde_json::from_str(&spec.input).unwrap_or_default();
        let Probe { read: wanted } = serde_json::from_str(&spec.input).unwrap_or_default();
        let kept = || {
            e.publish_kept
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        // Forgotten before anything can fail, so a read that did not finish is asked again.
        if wanted {
            kept().clear();
        }
        e.pr_topics.track(
            super::NAME,
            carry
                .repos
                .iter()
                .flat_map(|(repo, rc)| rc.told.open_topics(repo))
                .collect(),
        );
        let reg = registry()?;
        let rounds = store_view::Projection::hot(super::super::queue_step::edge::lc(e))?;
        rounds.batches_current().map_err(|e| e.to_string())?;
        let mut snap = Snapshot {
            world_running: !e.world.run_dir.join("world.halted").exists(),
            ..Snapshot::default()
        };
        let local: Vec<String> = reg
            .names()
            .into_iter()
            .filter(|n| reg.land(n) == "queue.local")
            .collect();
        let holds = local.iter().any(|n| {
            rounds
                .round_view(n)
                .is_ok_and(|v| !v.value.rounds.is_empty())
        });
        for name in local {
            let dir = root(&reg, &name)?;
            let landref = spira_config::repos::landref(&reg, &name).unwrap_or_default();
            let head_sha =
                match spira_config::git_refs::sha_of(std::path::Path::new(&dir), &landref) {
                    Some(sha) => sha,
                    None => git(&dir, &["rev-parse", &landref], Duration::from_secs(10))?,
                };
            let target = spira_config::repos::publish_forge(&reg, &name, &BTreeMap::new());
            let publish_mode = match spira_config::repos::publish_mode(&reg, &name) {
                spira_config::PublishMode::Push => "push",
                _ => "pr",
            };
            let at_forge = target.as_ref().is_some_and(|(remote, branch)| {
                crate::unpublished::published(std::path::Path::new(&dir), &landref, remote, branch)
            });
            let publish_rec = queue_kv(e, &name, "publish").as_ref().and_then(publish_rec);
            let stopped =
                spira_config::scoped_stop::stop_for(&e.world.run_dir, &name, "publish").is_some();
            let last = kept()
                .get(&name)
                .filter(|s| s.head_sha == head_sha && (stopped || !s.stopped))
                .cloned();
            let reused = last.is_some();
            let mut seen = match last {
                // The record moved or the read was acted on: what it said is no longer the forge.
                Some(s)
                    if s.rec_pr != publish_rec.as_ref().map(|r| r.pr)
                        || carry.repos.get(&name).is_some_and(|rc| rc.spent) =>
                {
                    continue
                }
                Some(s) => s,
                None => {
                    let s = read(
                        (&e.refs, &name),
                        std::path::Path::new(&dir),
                        target.as_ref(),
                        (&landref, &head_sha),
                        at_forge,
                        stopped,
                        publish_rec.as_ref(),
                    )?;
                    kept().insert(name.clone(), s.clone());
                    s
                }
            };
            if at_forge {
                (seen.forge_sha, seen.fetch_error, seen.diverged) =
                    (Some(head_sha.clone()), None, Some(false));
            }
            let Seen {
                forge_sha,
                fetch_error,
                trail,
                diverged,
                pr,
                pr_word,
                open_publish_prs,
                unanswered,
                ..
            } = seen;
            let red_marker =
                queue_kv(e, &name, "publish-red").and_then(|kv| kv.get("head").cloned());
            let fix_forward_live = queue_kv(e, &name, "publish-red")
                .and_then(|kv| kv.get("bead").cloned())
                .is_some_and(|bead| {
                    super::super::queue_step::edge::lc(e)
                        .answer(&["show", &bead])
                        .ok()
                        .is_some_and(|o| super::fix_forward_live(&o))
                });
            snap.repos.insert(
                name.clone(),
                Repo {
                    mode: "queue.local".into(),
                    publish_mode: publish_mode.into(),
                    unpublished: target.is_none(),
                    stopped,
                    publish_rec,
                    pr,
                    pr_word,
                    open_publish_prs,
                    forge_sha,
                    fetch_error,
                    trail,
                    unfetched: at_forge,
                    head_sha,
                    diverged,
                    red_marker,
                    fix_forward_live,
                    round_holds_hypervisor: holds,
                    unanswered,
                    kept: reused,
                    observed_at: spira_config::vtime::now_epoch(),
                    in_flight: None,
                },
            );
        }
        json(&snap)
    }

    /// The head pushed to a fresh `spira/publish/<stamp>` branch; answers the branch.
    pub fn push_branch(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let reg = registry()?;
        let (remote, _) = target(&reg, &p.repo)?;
        let branch = format!("spira/publish/{}", spira_config::vtime::now_epoch());
        let dir = root(&reg, &p.repo)?;
        moving(
            e,
            &p.repo,
            &dir,
            &format!("refs/remotes/{remote}/{branch}"),
            &p.head,
            || {
                git(
                    &dir,
                    &["push", &remote, &format!("{}:refs/heads/{branch}", p.head)],
                    Duration::from_secs(55),
                )
            },
        )?;
        json(&Pub { branch, ..p })
    }

    /// `publish_mode = push`: the forge branch fast-forwarded to the head (`:224-245`).
    pub fn push_forge(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let reg = registry()?;
        let (remote, branch) = target(&reg, &p.repo)?;
        let dir = root(&reg, &p.repo)?;
        moving(
            e,
            &p.repo,
            &dir,
            &format!("refs/remotes/{remote}/{branch}"),
            &p.head,
            || {
                git(
                    &dir,
                    &["push", &remote, &format!("{}:refs/heads/{branch}", p.head)],
                    Duration::from_secs(55),
                )
            },
        )?;
        Ok("{}".into())
    }

    /// The publish PR from the pushed branch onto the forge branch, preflighted.
    pub fn pr_create(_: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let reg = registry()?;
        let dir = root(&reg, &p.repo)?;
        let (_, forge_branch) = target(&reg, &p.repo)?;
        let pre = forge_call(&dir, "pr-preflight", &[&p.branch], None)?;
        if !pre.ok() {
            return Err(format!("pr-preflight {}: {}", p.branch, pre.err.trim()));
        }
        let range = if p.base.is_empty() {
            p.head.clone()
        } else {
            format!("{}..{}", p.base, p.head)
        };
        let subjects = git(
            &dir,
            &["log", "--format=%s", &range],
            Duration::from_secs(10),
        )
        .unwrap_or_default();
        let body = format!("Publish queue: {} landed on the local base since the last publish, for {}.\n\nThese commits already fast-forwarded the base locally; CI here is confirmation, not the gate. A red run files a fix-forward bead — it never rolls back production.\n\n{}", p.head, p.repo, subjects.lines().map(|s| format!("- {s}\n")).collect::<String>());
        let title = super::pr_title(&p.head, &p.repo);
        let r = forge_call(
            &dir,
            "pr-create",
            &[&p.branch, &forge_branch, &title],
            Some(body.trim_end().as_bytes()),
        )?;
        if !r.ok() {
            return Err(format!(
                "pr-create {}: rc={}: {}",
                p.branch,
                r.code,
                r.err.trim()
            ));
        }
        let pr = r
            .out
            .trim()
            .trim_start_matches('#')
            .parse()
            .map_err(|_| format!("forge returned no PR number for {}", p.branch))?;
        json(&Created { pr })
    }

    pub fn pr_close(_: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let r = forge_call(
            &root(&registry()?, &p.repo)?,
            "pr-close",
            &[&p.pr.to_string()],
            None,
        )?;
        r.ok()
            .then(|| "{}".to_string())
            .ok_or_else(|| format!("pr-close {}: {}", p.pr, r.err.trim()))
    }

    /// Removes the record only while it still names `p.pr`, under the queue lock: a missing record
    /// or one naming another PR is left alone, so a retry never deletes the next PR's record.
    pub fn retire(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        use queue::lock::Acquire;
        let p = input(spec)?;
        let _held = match queue::lock::try_lock_as(&e.world.queue_dir, &p.repo, "publish.retire") {
            Acquire::Held(g) => g,
            Acquire::Busy => {
                return Err(format!(
                    "{}: another queue operation holds the lock",
                    p.repo
                ))
            }
            Acquire::Unopenable => return Err(format!("{}: cannot open the queue lock", p.repo)),
        };
        let path = e.world.queue_dir.join(&p.repo).join("publish");
        let Some(kv) = queue::records::read_kv(&path)? else {
            return Ok("{}".into());
        };
        if kv.get("pr").map(|v| v.trim_start_matches('#')) != Some(p.pr.to_string().as_str()) {
            return Ok("{}".into());
        }
        std::fs::remove_file(&path)
            .map_err(|e| format!("{}: cannot remove the publish record: {e}", p.repo))?;
        queue::ops::landing_log(
            &e.world.run_dir,
            &format!(
                "QUEUE PUBLISH_SUPERSEDED {} repo={} pr={} action={}",
                spira_config::vtime::now_epoch(),
                p.repo,
                p.pr,
                p.subject
            ),
        );
        Ok("{}".into())
    }

    pub fn cancel_runs(_: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let dir = root(&registry()?, &p.repo)?;
        queue::ops::helpers::cancel_branch_runs(&forge()?, &dir, &p.branch, "publish")
            .then(|| "{}".to_string())
            .ok_or_else(|| format!("{}: not every run on {} was cancelled", p.repo, p.branch))
    }

    /// The publish branch's run, re-run once; the record then says `rerun=1`.
    pub fn rerun(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let dir = root(&registry()?, &p.repo)?;
        rerun_with(
            &|verb, args| forge_call(&dir, verb, args, None),
            &e.world.queue_dir,
            &e.world.run_dir,
            &p,
        )?;
        Ok("{}".into())
    }

    pub type ForgeCall<'a> = &'a dyn Fn(&str, &[&str]) -> Result<forge::client::Reply, String>;

    /// `rerun` over any forge call: one `landing.log` line for the re-run started, or refused.
    pub fn rerun_with(
        call: ForgeCall,
        queue_dir: &std::path::Path,
        run_dir: &std::path::Path,
        p: &Pub,
    ) -> Result<(), String> {
        let refuse = |run: &str, why: String| {
            queue::ops::landing_log(
                run_dir,
                &format!(
                    "QUEUE PUBLISH_RERUN_REFUSED {} repo={} pr={} run={run} why={why}",
                    spira_config::vtime::now_epoch(),
                    p.repo,
                    p.pr
                ),
            );
            Err(why)
        };
        let run = match call("run-id", &[&p.branch]) {
            Ok(r) => r
                .stdout()
                .map(|o| o.trim().to_string())
                .filter(|r| !r.is_empty()),
            Err(e) => return refuse("none", e.lines().next().unwrap_or("").into()),
        };
        let Some(run) = run else {
            return refuse("none", format!("no run on {}", p.branch));
        };
        let status = call("check-status", &[&p.branch])
            .ok()
            .and_then(|r| r.stdout())
            .unwrap_or_default();
        let field = |key: &str| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let (cause, market) = (
            field("runner-lost: ").unwrap_or_else(|| "untested".into()),
            field("runner-market: ").unwrap_or_else(|| "unknown".into()),
        );
        let r = match call("workflow-rerun", &[&run]) {
            Ok(r) => r,
            Err(e) => return refuse(&run, e.lines().next().unwrap_or("").into()),
        };
        if !r.ok() {
            let first = r.err.lines().next().unwrap_or("").trim();
            return refuse(&run, format!("code={} {first}", r.code));
        }
        queue::ops::landing_log(
            run_dir,
            &format!(
                "QUEUE PUBLISH_RERUN {} repo={} pr={} run={run} cause={cause} market={market}",
                spira_config::vtime::now_epoch(),
                p.repo,
                p.pr
            ),
        );
        write_record(queue_dir, p, None, spira_config::vtime::now_epoch())
    }

    /// The publish branch's gate started by dispatch (every suite), once; the record then says `ci_started`.
    pub fn start_ci(e: &Effects, k: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let dir = root(&registry()?, &p.repo)?;
        let r = forge_call(&dir, "dispatch", &[&p.branch, ""], None)?;
        if !r.ok() {
            return Err(format!("dispatch {}: {}", p.branch, r.err.trim()));
        }
        record(e, k, spec)
    }

    /// `queue/<repo>/publish`: a new PR's record, an adoption, or fields set on the open one.
    /// A whole record carries what queue's `settle_publish` refuses one without (`remote`,
    /// `forge_branch`) and the `members` its red path files the fix-forward for, as
    /// `queue publish` and `queue publish-settle`'s adoption wrote them.
    pub fn record(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let mut p = input(spec)?;
        let fresh = if p.record.is_empty() || p.record.contains_key("adopt") {
            let reg = registry()?;
            let dir = root(&reg, &p.repo)?;
            let (remote, forge_branch) = target(&reg, &p.repo)?;
            if p.record.contains_key("adopt") {
                adopted(&e.refs, &dir, &remote, &forge_branch, &mut p)?;
            }
            let members = range_members(e, &dir, &p.base, &p.head)?;
            Some(Fresh {
                remote,
                forge_branch,
                members,
            })
        } else {
            None
        };
        write_record(
            &e.world.queue_dir,
            &p,
            fresh.as_ref(),
            spira_config::vtime::now_epoch(),
        )?;
        Ok("{}".into())
    }

    /// The adopted PR's branch from the forge's open list, and its head and base as the remote
    /// holds them (`adopt_forge_publish`).
    fn adopted(
        refs: &spira_pub::refs::RefBus,
        dir: &std::path::Path,
        remote: &str,
        forge_branch: &str,
        p: &mut Pub,
    ) -> Result<(), String> {
        let listed = forge_call(dir, "pr-list-open", &[], None)?
            .stdout()
            .unwrap_or_default();
        p.branch = listed
            .lines()
            .filter_map(|l| l.split_once(' '))
            .find(|(n, _)| n.trim_start_matches('#').parse::<u64>() == Ok(p.pr))
            .map(|(_, b)| b.trim().to_string())
            .ok_or_else(|| format!("{}: PR {} is not among the forge's open PRs", p.repo, p.pr))?;
        for b in [p.branch.as_str(), forge_branch] {
            fetch_forge((refs, &p.repo), dir, remote, b, Duration::from_secs(30))?;
        }
        p.head = git(
            dir,
            &["rev-parse", &format!("refs/remotes/{remote}/{}", p.branch)],
            Duration::from_secs(10),
        )?;
        p.base = git(
            dir,
            &[
                "rev-parse",
                &format!("refs/remotes/{remote}/{forge_branch}"),
            ],
            Duration::from_secs(10),
        )?;
        Ok(())
    }

    /// The members of base..head: land commits, and beads the store records LANDED at a tip in
    /// the range (queue's `range_members`).
    fn range_members(
        e: &Effects,
        dir: &std::path::Path,
        base: &str,
        head: &str,
    ) -> Result<Vec<queue::model::Member>, String> {
        use queue::ports::Lc as _;
        let range = if base.is_empty() {
            head.to_string()
        } else {
            format!("{base}..{head}")
        };
        let commits = queue::publish_range::parse_log(&git(
            dir,
            &["log", "-z", "--format=%H%x1f%P%x1f%s", &range],
            Duration::from_secs(10),
        )?);
        let lc = queue::real::RealLc {
            bin: None,
            client: Some(super::super::queue_step::edge::lc(e)),
        };
        let ok = |args: &[&str]| git(dir, args, Duration::from_secs(10)).is_ok();
        let in_range = |t: &str| {
            queue::ident::check("tip", t).is_ok()
                && ok(&["cat-file", "-e", &format!("{t}^{{commit}}")])
                && ok(&["merge-base", "--is-ancestor", t, head])
                && (base.is_empty() || !ok(&["merge-base", "--is-ancestor", t, base]))
        };
        members_of(&commits, |ids| lc.bead_rows_of(ids), &in_range)
    }

    fn members_of(
        commits: &[queue::model::RangeCommit],
        rows_of: impl Fn(&[String]) -> Result<Vec<queue::model::LcBeadRow>, String>,
        in_range: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<queue::model::Member>, String> {
        let rows = rows_of(&queue::publish_range::candidate_ids(commits))?
            .into_iter()
            .map(|r| (r.bead_id.clone(), r))
            .collect();
        Ok(queue::publish_range::members(commits, &rows, in_range))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test_id(tj1ei7q)]
        #[test]
        fn hand_landed_beads_are_members_of_the_range() {
            let commit = |sha: &str, subject: &str| queue::model::RangeCommit {
                sha: sha.into(),
                parents: vec!["p".into()],
                subject: subject.into(),
            };
            let row = |id: &str, tip: &str| queue::model::LcBeadRow {
                bead_id: id.into(),
                state: "LANDED".into(),
                tip: Some(tip.into()),
                since: Some(1),
                blocked_by: Vec::new(),
                reason: None,
                holds: Vec::new(),
                stack: Default::default(),
                ejected_red_tip: None,
                round_red_tip: None,
                round_red_cause: None,
                holder: None,
                repo: None,
            };
            let commits = [commit("c2", "sp-b: x"), commit("c1", "sp-a: y")];
            let got = members_of(
                &commits,
                |_| Ok(vec![row("sp-a", "c1"), row("sp-b", "c2")]),
                &|_| true,
            )
            .unwrap();
            let got: Vec<_> = got.iter().map(|m| m.render()).collect();
            assert_eq!(got, vec!["sp-a:c1", "sp-b:c2"]);
        }
    }

    /// What a new record carries beyond the act's input: where it publishes and who is in it.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Fresh {
        pub remote: String,
        pub forge_branch: String,
        pub members: Vec<queue::model::Member>,
    }

    /// The record written under `queue_dir/<repo>/publish`: whole when `p.record` is empty (a
    /// new PR) or names an adoption, from `fresh`; else `p.record`'s fields set on the record
    /// there, the rest kept.
    pub fn write_record(
        queue_dir: &std::path::Path,
        p: &Pub,
        fresh: Option<&Fresh>,
        opened: u64,
    ) -> Result<(), String> {
        let path = queue_dir.join(&p.repo).join("publish");
        let rec = if p.record.is_empty() || p.record.contains_key("adopt") {
            let f = fresh.ok_or_else(|| {
                format!(
                    "{}: a new publish record needs its remote, forge branch and members",
                    p.repo
                )
            })?;
            let mut rec = queue::records::Kv::default();
            for (k, v) in [
                ("pr", p.pr.to_string()),
                ("head", p.head.clone()),
                ("base", p.base.clone()),
                ("members", queue::model::render_members(&f.members)),
                ("opened", opened.to_string()),
                ("branch", p.branch.clone()),
                ("remote", f.remote.clone()),
                ("forge_branch", f.forge_branch.clone()),
            ] {
                rec.push(k, &v);
            }
            rec
        } else {
            let mut rec = queue::records::read_kv(&path)?.unwrap_or_default();
            for (k, v) in &p.record {
                match rec.lines.iter_mut().find(|(f, _)| f == k) {
                    Some(l) => l.1 = v.clone(),
                    None => rec.push(k, v),
                }
            }
            rec
        };
        queue::records::write_atomic(&path, &rec.render())
    }

    /// What `publish.settle` did: merged, or why it waits for the next tick.
    #[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub struct Settled {
        pub settled: bool,
        #[serde(default)]
        pub why: String,
        /// Waiting on the queue lock, which no event reports.
        #[serde(default)]
        pub busy: bool,
    }

    fn waits(why: impl Into<String>) -> Result<String, String> {
        json(&Settled {
            settled: false,
            why: why.into(),
            busy: false,
        })
    }

    /// queue's `settle_publish`, green half, under the queue lock: the record's PR open and its CI
    /// green on the record's branch, the forge branch fast-forwarded to the record's head, the PR
    /// closed and the record retired. A PR that is not open, or not green, waits; a refused
    /// fast-forward is an error and the record stays for a hand look.
    pub fn settle(e: &Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
        use queue::lock::Acquire;
        let p = input(spec)?;
        let _held = match queue::lock::try_lock_as(&e.world.queue_dir, &p.repo, "publish.settle") {
            Acquire::Held(g) => g,
            Acquire::Busy => {
                return json(&Settled {
                    settled: false,
                    why: "another queue operation holds the lock".into(),
                    busy: true,
                })
            }
            Acquire::Unopenable => return Err(format!("{}: cannot open the queue lock", p.repo)),
        };
        let qdir = e.world.queue_dir.join(&p.repo);
        let Some(kv) = queue::records::read_kv(&qdir.join("publish"))? else {
            return waits("no publish record");
        };
        if let Some(f) = queue::ops::verdict::publish_record_missing(&kv) {
            return Err(format!(
                "{}: the publish record has no {f} — left for a hand look",
                p.repo
            ));
        }
        let field = |k: &str| kv.get(k).unwrap_or_default().to_string();
        let (pr, head, branch, remote, forge_branch) = (
            field("pr"),
            field("head"),
            field("branch"),
            field("remote"),
            field("forge_branch"),
        );
        if pr.trim_start_matches('#') != p.pr.to_string() {
            return waits(format!("the record names PR {pr}, not {}", p.pr));
        }
        let dir = root(&registry()?, &p.repo)?;
        let state = forge_call(&dir, "pr-state", &[&pr], None)?
            .stdout()
            .unwrap_or_default();
        if !state.trim().eq_ignore_ascii_case("open") {
            return waits(format!("PR {pr} is {}", state.trim()));
        }
        let status = forge_call(&dir, "check-status", &[&pr, &branch], None)?
            .stdout()
            .unwrap_or_default();
        let ci = queue::ops::verdict::normalize_status(status.lines().next().unwrap_or("").trim())
            .to_string();
        if ci != "green" {
            return waits(format!("PR {pr} CI is {ci}"));
        }
        moving(e, &p.repo, &dir, &format!("refs/remotes/{remote}/{forge_branch}"), &head, || git(&dir, &["push", &remote, &format!("{head}:refs/heads/{forge_branch}")], Duration::from_secs(55))).map_err(|why| format!("publish PR {pr} green but {remote}/{forge_branch} would not fast-forward to {head}: {why}"))?;
        let closed = forge_call(&dir, "pr-close", &[&pr], None)?;
        for f in ["publish", "publish-red-streak", "publish-fault-retries"] {
            let _ = std::fs::remove_file(qdir.join(f));
        }
        queue::ops::landing_log(
            &e.world.run_dir,
            &format!(
                "QUEUE PUBLISH_GREEN {} repo={} pr={pr} head={head}",
                spira_config::vtime::now_epoch(),
                p.repo
            ),
        );
        json(&Settled {
            settled: true,
            busy: false,
            why: if closed.ok() {
                String::new()
            } else {
                format!("merged; pr-close {pr}: {}", closed.err.trim())
            },
        })
    }

    pub fn notify(e: &Effects, k: &str, spec: &EffectSpec) -> Result<String, String> {
        let p = input(spec)?;
        let s = super::super::queue_step::Step {
            repo: p.repo,
            subject: p.subject,
            body: p.body,
            ..Default::default()
        };
        let spec = EffectSpec::keyed(
            spec.name.clone(),
            spec.key.clone(),
            serde_json::to_string(&s).map_err(|e| e.to_string())?,
            spec.deadline_ms,
        );
        super::super::queue_step::edge::notify(e, k, &spec)
    }
}

/// Whether the publish-red fix-forward bead is still live, from `spira-lc show`'s typed row: a
/// row in any terminal state (LANDED, SUPERSEDED, DROPPED, DONE) is not, so the red is filed
/// again; an unreadable answer or no row is not live either.
pub fn fix_forward_live(show_json: &str) -> bool {
    spira_store::lc_state::parse_show(show_json)
        .ok()
        .flatten()
        .is_some_and(|r| !r.terminal())
}

#[cfg(test)]
mod due_tests {
    use super::*;

    fn repo(observed_at: u64, ci: &str, rec: PublishRec) -> Repo {
        Repo {
            observed_at,
            publish_rec: Some(rec),
            pr: Pr::Open {
                ci: ci.into(),
                behind: false,
                tries: 0,
                fail: String::new(),
            },
            ..Repo::default()
        }
    }

    #[test_id(tmjpbz9)]
    #[test]
    fn a_deferral_is_looked_at_when_its_span_from_the_first_deferral_has_passed() {
        let rc = RepoCarry {
            state: State::Deferred,
            deferred_ticks: 2,
            deferred_at: 1_000,
            ..RepoCarry::default()
        };
        let policy = Policy {
            defer_max: 3,
            no_run_secs: None,
        };
        assert_eq!(
            look_in_s(&policy, &rc, &repo(1_100, "pending", PublishRec::default())),
            Some(3 * (CADENCE_MS / 2000) - 100)
        );
    }

    #[test_id(t06p6qs)]
    #[test]
    fn a_deferral_past_its_span_asks_for_no_look() {
        let rc = RepoCarry {
            state: State::Deferred,
            deferred_ticks: 1,
            deferred_at: 1_000,
            ..RepoCarry::default()
        };
        let policy = Policy {
            defer_max: 3,
            no_run_secs: None,
        };
        assert_eq!(
            look_in_s(
                &policy,
                &rc,
                &repo(
                    1_000 + 3 * (CADENCE_MS / 2000),
                    "pending",
                    PublishRec::default()
                )
            ),
            None
        );
    }

    #[test_id(tsv3pqp)]
    #[test]
    fn a_ci_with_no_run_is_looked_at_when_it_passes_its_bound() {
        let rec = PublishRec {
            ci_started: 1_000,
            ..PublishRec::default()
        };
        let policy = Policy {
            defer_max: 3,
            no_run_secs: Some(600),
        };
        assert_eq!(
            look_in_s(
                &policy,
                &RepoCarry::default(),
                &repo(1_100, "no_run", rec.clone())
            ),
            Some(500)
        );
        assert_eq!(
            look_in_s(
                &policy,
                &RepoCarry::default(),
                &repo(1_700, "no_run", rec.clone())
            ),
            None,
            "past its bound it is acted on, not waited for"
        );
        assert_eq!(
            look_in_s(&policy, &RepoCarry::default(), &repo(1_100, "pending", rec)),
            None,
            "a CI that has a run has no no-run clock"
        );
    }

    #[test_id(t5qer0o)]
    #[test]
    fn the_carried_look_is_the_first_one_still_ahead() {
        let at = |name: &str, ms| {
            (
                name.to_string(),
                RepoCarry {
                    look_at_ms: ms,
                    ..RepoCarry::default()
                },
            )
        };
        let carry = Carry {
            repos: [at("a", 10), at("b", 500), at("c", 900)].into(),
        };
        assert_eq!(next_due(&carry, 100), Some(500));
    }

    #[test_id(t98gz64)]
    #[test]
    fn a_read_already_acted_on_is_not_acted_on_again_until_the_forge_is_read_anew() {
        let green = Repo {
            mode: "queue.local".into(),
            ..repo(
                1_000,
                "green",
                PublishRec {
                    pr: 31,
                    head: "h1".into(),
                    ..PublishRec::default()
                },
            )
        };
        let snap = |repo: Repo| Snapshot {
            repos: [("spira".to_string(), repo)].into(),
            world_running: true,
        };
        let settles = |carry: &Carry, repo: Repo| {
            decide(carry, &snap(repo))
                .1
                .iter()
                .filter(|a| a.effect == SETTLE)
                .count()
        };
        let (acted, _) = decide(&Carry::default(), &snap(green.clone()));
        let (idle, _) = on_outcome(&acted, SETTLE, true, "{}", &Pub::on("spira"), 1_001);
        assert_eq!(
            settles(
                &idle,
                Repo {
                    kept: true,
                    ..green.clone()
                }
            ),
            0
        );
        assert_eq!(settles(&idle, green), 1, "a new read is acted on");
    }

    #[test_id(tglipbg)]
    #[test]
    fn a_read_made_while_the_world_is_halted_is_still_a_new_one() {
        let carry = Carry {
            repos: [(
                "spira".to_string(),
                RepoCarry {
                    spent: true,
                    ..RepoCarry::default()
                },
            )]
            .into(),
        };
        let halted = |kept: bool| {
            decide(
                &carry,
                &Snapshot {
                    repos: [(
                        "spira".to_string(),
                        Repo {
                            kept,
                            ..Repo::default()
                        },
                    )]
                    .into(),
                    world_running: false,
                },
            )
            .0
            .repos["spira"]
                .spent
        };
        assert_eq!((halted(false), halted(true)), (false, true));
    }
}
