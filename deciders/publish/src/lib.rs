//! What `publish` decides: for each repository that publishes, whether to push the landed head,
//! open or settle its publish pull request, retire a gone one, rerun or page. The store reads
//! arrive as declared facts; the registry, git, files and forge are the observe's answer; each
//! push, pull-request call, record, settle and mail is a request.

use std::collections::BTreeMap;

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, ForgeKind, Input, Outcome as Answer,
    Request, Root, Row, Values, Watch,
};
use serde::{Deserialize, Serialize};
use task_names::EventKindTag;
pub use task_names::LOST_AT_RESTART;
pub use task_names::{Act, PUBLISH_WANTED};

use crate::queue_step::admits;
use crate::queue_step::told::{self as pr_topics, Told};

pub mod rules;

pub const NAME: &str = "publish";
pub const STREAM: &str = "task.publish";
pub const TICK: EventKindTag = "publish.tick";
pub const STATE: EventKindTag = "publish.state";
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
/// The notes of an ended fetch episode moved from the session mailbox to the archive.
pub const ARCHIVE_NOTES: &str = "publish.archive_notes";
/// A green open publish PR merged: the forge branch fast-forwarded to its head (sp-hw3qio).
pub const SETTLE: &str = "publish.settle";
/// A publish PR with no gate run past the bound: its CI started once by dispatch on its branch.
pub const START_CI: &str = "publish.start_ci";
/// Publishes `pr/<repo>/<n>` for a publish PR this task read, stamped `publish`.
pub const PR_TOPIC: &str = "publish.pr_topic";

/// The retry spacing after a failed effect, and the unit of a deferral's span.
pub const CADENCE_MS: u64 = 1_800_000;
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
    (ARCHIVE_NOTES, 5_000),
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
    ARCHIVE_NOTES,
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
    ) -> rules::Pr {
        match self {
            Pr::Open {
                ci, behind, tries, ..
            } => {
                let ci = match ci.as_str() {
                    "untested" => rules::Ci::Untested,
                    "no_run" => {
                        let rec = rec.cloned().unwrap_or_default();
                        let since = if rec.ci_started > 0 {
                            rec.ci_started
                        } else {
                            rec.opened
                        };
                        rules::Ci::NoRun {
                            past: since > 0
                                && no_run_secs.is_some_and(|bound| {
                                    observed_at.saturating_sub(since) >= bound
                                }),
                            started: rec.ci_started > 0,
                        }
                    }
                    other => rules::ci_of(other),
                };
                rules::Pr::Open {
                    ci,
                    behind: *behind,
                    tries: u8::try_from(*tries).unwrap_or(u8::MAX),
                }
            }
            Pr::Gone => rules::Pr::Gone,
            Pr::Unknown => rules::Pr::Unknown,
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
    /// Where a `push`-mode repo publishes: the remote and its branch.
    #[serde(default)]
    pub remote: String,
    #[serde(default)]
    pub forge_branch: String,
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
    /// When the fetch this read ran (or, `kept`, repeats) began, on `observed_at`'s clock; a failed
    /// fetch always carries it.
    #[serde(default)]
    pub fetch_began: Option<u64>,
    /// The runtime process that ran that fetch.
    #[serde(default)]
    pub fetch_process: String,
    /// A release activation was running during that fetch.
    #[serde(default)]
    pub fetch_in_activation: bool,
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

/// Land-ref commits the forge tip lacks (`crate::unpublished::measure_repo`).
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
    /// The process of the reference failure and its `observed_at`: only a fetch that process began
    /// later shows the failure lasting.
    #[serde(default)]
    pub process: String,
    #[serde(default)]
    pub seen_at: u64,
    /// The message and count mailed, set once an episode; a count of `None` could not be taken.
    #[serde(default)]
    pub noted: Option<(String, Option<u64>)>,
}

impl FetchFailing {
    /// Names this episode in its notes, so its end can find them.
    fn episode(&self, repo: &str) -> String {
        format!("{repo}/fetch/{}", self.since)
    }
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
    /// Ended episodes whose notes are not yet known to be archived.
    #[serde(default)]
    pub unarchived: Vec<String>,
    /// The PR whose failed retirement was mailed: no second note until a retirement of it
    /// succeeds or the record stops naming it.
    #[serde(default)]
    pub unretired: Option<u64>,
    /// The PR whose retirement a held queue lock refused, to be asked again while the record
    /// names it, even by a pass the publish under way would otherwise end early.
    #[serde(default)]
    pub retire_owed: Option<u64>,
    /// The PR whose unresolved no-run bound was already paged: one note per PR.
    #[serde(default)]
    pub no_run_key_noted: Option<u64>,
    /// The PR whose unmapped CI workflow was already mailed: one note per PR.
    #[serde(default)]
    pub missing_workflow_told: Option<u64>,
    /// The engine time (ms) of the next look a running clock asks for: the spacing between deferrals, or the no-run bound.
    #[serde(default)]
    pub look_at_ms: u64,
    /// The last read has been acted on: only a new one may be acted on again.
    #[serde(default)]
    pub spent: bool,
    /// The engine time (ms) the read is due again after a busy queue lock.
    #[serde(default)]
    pub retry_at_ms: u64,
    /// The `pr/<repo>/<n>` states this task has published for the repo's publish PRs.
    #[serde(default)]
    pub told: Told,
    /// The plan of a direct update whose outcome is not known: read against the remote before
    /// anything is planned again.
    #[serde(default)]
    pub pushing: Option<Pub>,
    /// The head whose missing evidence was last told about: one note per head.
    #[serde(default)]
    pub unproven_head: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub repos: BTreeMap<String, RepoCarry>,
}

/// What the observe answers: the snapshot, and every repository that lands on a local ref, which
/// the snapshot leaves out when it has nothing new to decide from. A double that answers a bare
/// snapshot names none, and its repositories are the local ones.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observed {
    #[serde(flatten)]
    pub snapshot: Snapshot,
    #[serde(default)]
    pub local: Vec<String>,
}

/// What the observe is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserveIn {
    /// Something announced the forge may have changed.
    #[serde(default)]
    pub read: bool,
    /// The repositories whose last read has been acted on.
    #[serde(default)]
    pub spent: Vec<String>,
    /// The open pull-request topics the carry holds, for the publisher.
    #[serde(default)]
    pub tracked: pr_topics::Topics,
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
    /// The remote revision a direct update was decided from.
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub branch: String,
    /// PUSH_FORGE: the remote the branch is on.
    #[serde(default)]
    pub remote: String,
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
    /// NOTIFY and ARCHIVE_NOTES: the fetch episode a note belongs to.
    #[serde(default)]
    pub episode: String,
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

/// What `publish.push_forge` did with its plan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Push {
    /// The remote holds the head, and the publication is recorded.
    #[default]
    Settled,
    /// The landed head, the destination or the remote revision moved: the plan is stale.
    Dropped,
    /// Something holds the publication.
    Held,
    /// The head has no landed bead or no evidence.
    Missing,
    /// The queue lock is held by another operation.
    Busy,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pushed {
    #[serde(default)]
    pub outcome: Push,
    #[serde(default)]
    pub why: String,
    /// What produces the missing evidence.
    #[serde(default)]
    pub command: String,
}

/// The phase of a settle: the look reads under the queue lock, the merge acts on what it saw.
pub const PHASE: &str = "phase";
pub const LOOK: &str = "look";
pub const MERGE: &str = "merge";

/// What `publish.retire` answers; a record already gone, or naming another PR, is not `busy`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retired {
    /// Another queue operation holds the lock; nothing was retired.
    #[serde(default)]
    pub busy: bool,
}

/// What `publish.settle` did in its merge phase: merged, or why it waits for the next tick.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    pub settled: bool,
    #[serde(default)]
    pub why: String,
    /// Waiting on the queue lock, which no event reports.
    #[serde(default)]
    pub busy: bool,
}

/// What `publish.settle` read in its look phase, under the queue lock.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Looked {
    /// Another queue operation holds the lock.
    #[serde(default)]
    pub busy: bool,
    /// The record's fields; `None` when there is no record.
    #[serde(default)]
    pub record: Option<BTreeMap<String, String>>,
    /// The forge's `pr-state` word for the record's PR; empty when it was not read.
    #[serde(default)]
    pub pr_state: String,
    /// The forge's `check-status` for the record's PR; empty when it was not read.
    #[serde(default)]
    pub status: String,
}

/// The fields a publish record must hold for its PR to be settled.
pub const RECORD_FIELDS: &[&str] = &["pr", "branch", "remote", "forge_branch", "head"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The PR is open and green on the record's branch: fast-forward the forge to its head.
    Merge,
    /// Nothing to merge yet; the next look decides again.
    Wait(String),
    /// The record cannot be settled and is left for a hand look.
    Fault(String),
}

/// Whether the look says PR `pr` of `repo` is to be merged now.
pub fn merge_verdict(repo: &str, pr: u64, seen: &Looked) -> Verdict {
    let Some(kv) = &seen.record else {
        return Verdict::Wait("no publish record".into());
    };
    let field = |k: &str| kv.get(k).map(String::as_str).unwrap_or_default();
    if let Some(missing) = RECORD_FIELDS.iter().find(|k| field(k).is_empty()) {
        return Verdict::Fault(format!(
            "{repo}: the publish record has no {missing} — left for a hand look"
        ));
    }
    let named = field("pr");
    if named.trim_start_matches('#') != pr.to_string() {
        return Verdict::Wait(format!("the record names PR {named}, not {pr}"));
    }
    if !seen.pr_state.trim().eq_ignore_ascii_case("open") {
        return Verdict::Wait(format!("PR {named} is {}", seen.pr_state.trim()));
    }
    let ci = crate::queue_step::normalize_status(seen.status.lines().next().unwrap_or("").trim());
    if ci != "green" {
        return Verdict::Wait(format!("PR {named} CI is {ci}"));
    }
    Verdict::Merge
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

fn table_step<S: Copy + PartialEq + std::fmt::Debug, T: Copy + PartialEq + std::fmt::Debug>(
    task: &str,
    table: &[(S, T, S)],
    state: S,
    event: T,
) -> Result<S, String> {
    table
        .iter()
        .find(|(s, t, _)| *s == state && *t == event)
        .map(|(_, _, to)| *to)
        .ok_or_else(|| format!("{task}: {event:?} is not legal in state {state:?}"))
}

pub use watcher_pure::iso8601::stamp as iso8601;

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
    match rules::decide(pr.map(|pr| pr.core(rec, observed_at, policy.no_run_secs))) {
        rules::Settle::Open => Settle::Open,
        rules::Settle::Wait => Settle::Wait,
        rules::Settle::Parked => Settle::Parked,
        rules::Settle::Rerun => Settle::Rerun,
        rules::Settle::Alarm => Settle::Alarm,
        rules::Settle::Retire => Settle::Retire,
        rules::Settle::Supersede => Settle::Supersede,
        rules::Settle::StartCi => Settle::StartCi,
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

    /// Pages once per PR that it has no CI run, and sets `no_run_paged` on the record.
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

    /// Mails, once an episode, a fetch that fails again after its failure was observed. A kept
    /// read, a fetch already running by then and one an activation loads down prove nothing
    /// lasts; nor does another process's first failure, which becomes the one to outlast. A count
    /// that cannot be taken is mailed too: it is not a count of zero.
    fn fetch_episode(&mut self, r: &Repo) {
        if r.mode != "queue.local" || r.unpublished || r.stopped {
            return;
        }
        let Some(why) = &r.fetch_error else {
            if !r.unfetched {
                self.end_fetch_episode();
            }
            return;
        };
        if r.kept {
            return;
        }
        let Some(began) = r.fetch_began else {
            eprintln!(
                "{NAME}: {}: a failed fetch carries no begin stamp; the observe is defective",
                self.repo
            );
            return;
        };
        let why = clipped(why);
        let Some(episode) = &mut self.rc.fetch_failing else {
            self.rc.fetch_failing = Some(FetchFailing {
                since: r.observed_at,
                first: why,
                process: r.fetch_process.clone(),
                seen_at: r.observed_at,
                noted: None,
            });
            return;
        };
        if episode.process != r.fetch_process {
            episode.process = r.fetch_process.clone();
            episode.seen_at = r.observed_at;
            return;
        }
        if began <= episode.seen_at || r.fetch_in_activation || episode.noted.is_some() {
            return;
        }
        let trail = r
            .trail
            .clone()
            .unwrap_or_else(|| Err("the probe did not count it".into()));
        let count = trail.as_ref().ok().map(|t| t.count);
        if count == Some(0) {
            return;
        }
        episode.noted = Some((why.clone(), count));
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
                episode: episode.episode(self.repo),
                subject: format!("publish fetch failed for {}", self.repo),
                body,
                ..Pub::on(self.repo)
            }
            .act(NOTIFY),
        );
    }

    /// Ends the fetch episode; one that mailed has notes to archive.
    fn end_fetch_episode(&mut self) {
        if let Some(ended) = self.rc.fetch_failing.take().filter(|e| e.noted.is_some()) {
            self.rc.unarchived.push(ended.episode(self.repo));
        }
    }

    /// Asked on every read until one succeeds: a failed or lost request leaves a stale note.
    fn archive_ended_episodes(&mut self) {
        for episode in &self.rc.unarchived {
            self.acts.push(
                Pub {
                    key: format!("{episode}/ended"),
                    episode: episode.clone(),
                    ..Pub::on(self.repo)
                }
                .act(ARCHIVE_NOTES),
            );
        }
    }

    fn observe(&mut self, policy: &Policy, r: &Repo) {
        if self.rc.unretired != r.publish_rec.as_ref().map(|rec| rec.pr) {
            self.rc.unretired = None;
        }
        self.fetch_episode(r);
        self.archive_ended_episodes();
        self.say_open(r);
        self.act_on(policy, r);
        self.retire_owed(r);
    }

    /// Asks the owed retirement again, unless this pass already did or the record moved on.
    fn retire_owed(&mut self, r: &Repo) {
        let named = r.publish_rec.as_ref().map(|rec| rec.pr);
        match self.rc.retire_owed {
            Some(pr) if named != Some(pr) => self.rc.retire_owed = None,
            Some(pr) if r.pr == Pr::Gone => self.retire(pr, "Retire"),
            _ => {}
        }
    }

    fn act_on(&mut self, policy: &Policy, r: &Repo) {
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
        if let Some(plan) = self.rc.pushing.clone().filter(|_| r.publish_mode == "push") {
            self.go(Trigger::OpenPush);
            self.acts.push(reconciling(&plan).act(PUSH_FORGE));
            return;
        }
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
                self.settle(rec.pr, &rec.head, &rec.branch, LOOK);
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
                if let Pr::Open { ci, fail, .. } = &r.pr {
                    if ci == "missing_workflow" && self.rc.missing_workflow_told != Some(pr) {
                        self.rc.missing_workflow_told = Some(pr);
                        let repo = self.repo;
                        self.notify(
                            pr,
                            format!("publish PR {pr}: {repo} has no workflow {fail}"),
                            format!("{repo} has no workflow named {fail}, the name spira.forge_workflows resolves for it, so publish PR {pr} is left waiting. Add {repo}=<workflow name> to spira.forge_workflows."),
                        );
                    }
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
        self.rc.retire_owed = None;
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

    /// `publish.settle` for PR `pr` at `head`, in `phase`: the look reads the record, the PR's
    /// state and its CI under the queue lock, and the merge is asked for only on what it saw.
    fn settle(&mut self, pr: u64, head: &str, branch: &str, phase: &str) {
        let key = match phase {
            MERGE => format!("{}/{pr}/{head}/{MERGE}", self.repo),
            _ => format!("{}/{pr}/{head}", self.repo),
        };
        self.acts.push(
            Pub {
                pr,
                head: head.into(),
                branch: branch.into(),
                key,
                record: [(PHASE.to_string(), phase.to_string())].into(),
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
            let plan = Pub {
                key: format!("{}/forge/{}", self.repo, r.head_sha),
                remote: r.remote.clone(),
                branch: r.forge_branch.clone(),
                ..at
            };
            self.rc.pushing = Some(plan.clone());
            self.acts.push(plan.act(PUSH_FORGE));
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

    fn not_merged(&mut self, p: &Pub, why: &str) {
        self.notify(
            p.pr,
            format!("publish PR {} for {} green but not merged", p.pr, self.repo),
            why.to_string(),
        );
    }

    fn outcome(&mut self, effect: &str, ok: bool, body: &str, p: &Pub) {
        if ok && effect == PR_CLOSE && !p.title.is_empty() {
            self.say(p.pr, pr_topics::CLOSED, "");
        }
        if ok && effect == RETIRE {
            if busy(effect, ok, body) {
                self.rc.retire_owed = Some(p.pr);
            } else if self.rc.unretired == Some(p.pr) {
                self.rc.unretired = None;
            }
        }
        if ok && effect == ARCHIVE_NOTES {
            self.rc.unarchived.retain(|e| *e != p.episode);
        }
        match (self.rc.state, effect, ok) {
            // Before the lost-at-restart arm: nothing drives a retirement whose record moved on.
            (_, RETIRE, false) if self.rc.unretired != Some(p.pr) => {
                self.rc.unretired = Some(p.pr);
                self.notify(
                    p.pr,
                    format!("publish PR {} for {} not retired", p.pr, self.repo),
                    body.trim().to_string(),
                );
            }
            // Not a failed act: the next observe finds it gone from flight and drives it again.
            _ if !ok && body == LOST_AT_RESTART => {}
            (State::Adopting, RECORD, true) => {
                // The adopted PR may already be green (PR #989 was, for 16 h): settle it now.
                self.go(Trigger::SettleGreen);
                self.settle(p.pr, &p.head, &p.branch, LOOK);
            }
            (State::Adopting, RECORD, false) => {
                self.go(Trigger::EffectFailed);
            }
            (State::Merging, SETTLE, true)
                if p.record.get(PHASE).map(String::as_str) == Some(LOOK) =>
            {
                let seen: Looked = serde_json::from_str(body).unwrap_or_default();
                match merge_verdict(self.repo, p.pr, &seen) {
                    Verdict::Merge => {
                        let held = |k: &str| {
                            seen.record
                                .as_ref()
                                .and_then(|r| r.get(k))
                                .cloned()
                                .unwrap_or_default()
                        };
                        self.settle(p.pr, &held("head"), &held("branch"), MERGE)
                    }
                    Verdict::Wait(_) => {
                        self.go(Trigger::EffectSucceeded);
                    }
                    Verdict::Fault(why) => {
                        self.go(Trigger::EffectFailed);
                        self.not_merged(p, &why);
                    }
                }
            }
            (State::Merging, SETTLE, ok) => {
                self.go(if ok {
                    Trigger::EffectSucceeded
                } else {
                    Trigger::EffectFailed
                });
                if !ok {
                    self.not_merged(p, body.trim());
                } else if serde_json::from_str::<Settled>(body).is_ok_and(|s| s.settled) {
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
                let pushed: Pushed = serde_json::from_str(body).unwrap_or_default();
                self.rc.spent = false;
                self.rc.pushing = None;
                match pushed.outcome {
                    Push::Settled | Push::Dropped | Push::Held | Push::Busy => {
                        self.rc.refused_head = None;
                        self.go(Trigger::EffectSucceeded);
                    }
                    Push::Missing => {
                        self.go(Trigger::EffectFailed);
                        if self.rc.unproven_head.as_deref() != Some(p.head.as_str()) {
                            self.rc.unproven_head = Some(p.head.clone());
                            let how = if pushed.command.is_empty() {
                                String::new()
                            } else {
                                format!(" Produce it with: {}.", pushed.command)
                            };
                            self.notify(
                                0,
                                format!("publish refused for {}", self.repo),
                                format!(
                                    "{} cannot be published: {}.{how} It is published once that is recorded.",
                                    p.head,
                                    pushed.why.trim_end_matches('.')
                                ),
                            );
                        }
                    }
                }
            }
            (State::Opening, PUSH_FORGE, false)
                if body.starts_with("timed out") && !p.key.ends_with(RECONCILE) =>
            {
                // Whether the remote took the update is unknown: read it before mailing anything.
                self.go(Trigger::PushSucceeded);
                self.acts.push(reconciling(p).act(PUSH_FORGE));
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

/// The suffix of the key a plan is asked again under, to read the remote before writing it.
const RECONCILE: &str = ":reconcile";

/// The plan asked again under its own key, to read the remote before anything is written.
fn reconciling(plan: &Pub) -> Pub {
    let key = plan.key.trim_end_matches(RECONCILE);
    Pub {
        key: format!("{key}{RECONCILE}"),
        ..plan.clone()
    }
}

/// Seconds a deferral lasts from the first one: the give-up moment, whatever wakes the task before it.
pub fn deferral_s(policy: &Policy) -> u64 {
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
            .any(|a| !matches!(a.effect.as_str(), NOTIFY | ARCHIVE_NOTES | PR_TOPIC));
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

/// The fact name of the rounds the store holds, open ones and those opened this second.
pub const BATCHES: &str = "batches";
/// The fact name of the effects the scheduler has asked for and not had answered.
pub const OPEN_EFFECTS: &str = "open-effects";
/// What the store calls a round that has ended.
const ENDED: [&str; 2] = ["LANDED", "ABANDONED"];
/// How long a request stays in the carry's `asked` with no answer: past the longest deadline.
const ASKED_KEPT_MS: u64 = 600_000;
/// The prefix of a forge delivery in [`Input::delivered`].
pub const FORGE_DELIVERY: &str = "forge:";

/// The carry as the scheduler stores it: each repository's, and the requests asked for and not
/// yet answered, because a request a halt holds is in none of the store's open effects.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    /// The reads and effects that failed in a row.
    pub failures: u32,
    pub repos: BTreeMap<String, RepoCarry>,
    pub asked: BTreeMap<String, Flight>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flight {
    pub repo: String,
    pub effect: String,
    pub at_ms: u64,
}

impl Kept {
    fn carry(&self) -> Carry {
        Carry {
            repos: self.repos.clone(),
        }
    }

    fn with(&self, carry: Carry) -> Kept {
        Kept {
            failures: self.failures,
            repos: carry.repos,
            asked: self.asked.clone(),
        }
    }
}

/// The config keys' values, as the decider takes them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub pinned: BTreeMap<String, String>,
    pub policy: Policy,
}

impl Config {
    pub fn new(pinned: BTreeMap<String, String>) -> Config {
        Config {
            policy: Policy::pinned(&pinned),
            pinned,
        }
    }
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let read = |fact: &str, argv: &[&str]| {
            Ask::read(fact, argv.iter().map(|a| Arg::text(a)).collect())
        };
        Decide {
            asks: vec![
                read(BATCHES, &["list", "--batches", "--window", "1"]),
                read(OPEN_EFFECTS, &["journal", "open-effects"]),
            ],
        }
    }
}

fn deadline_of(effect: &str) -> u64 {
    ACTS.iter()
        .find(|(n, _)| *n == effect)
        .map_or(OBSERVE_DEADLINE_MS, |(_, d)| *d)
}

fn flight_key(effect: &str, input: &str) -> String {
    format!("{effect}:{:016x}", crate::queue_step::fnv1a(input))
}

/// Whether the rounds the store listed hold an open one of a repository of `snap`.
fn holding(listed: &str, local: &[String]) -> Result<bool, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(listed).map_err(|e| format!("{BATCHES} is unreadable: {e}"))?;
    Ok(rows.iter().any(|row| {
        let ended = row["state"].as_str().is_some_and(|s| ENDED.contains(&s));
        !ended
            && row["repo"]
                .as_str()
                .is_some_and(|repo| local.iter().any(|l| l == repo))
    }))
}

/// The names of this task's effects asked for and not answered, by the repo each one's input names.
fn flying(listed: &str) -> Result<BTreeMap<String, Vec<String>>, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(listed).map_err(|e| format!("{OPEN_EFFECTS} is unreadable: {e}"))?;
    let mut by_repo: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows.iter().filter(|r| r["stream"] == STREAM) {
        let (Some(name), Some(input)) =
            (row["spec"]["name"].as_str(), row["spec"]["input"].as_str())
        else {
            continue;
        };
        if let Some(p) = serde_json::from_str::<Pub>(input)
            .ok()
            .filter(|p| !p.repo.is_empty())
        {
            by_repo.entry(p.repo).or_default().push(name.to_string());
        }
    }
    Ok(by_repo)
}

/// Whether a settle's, a retirement's or an update's answer says the queue lock was busy, which no event reports.
fn busy(effect: &str, ok: bool, body: &str) -> bool {
    ok && match effect {
        SETTLE => {
            serde_json::from_str::<Settled>(body).is_ok_and(|s| s.busy)
                || serde_json::from_str::<Looked>(body).is_ok_and(|l| l.busy)
        }
        RETIRE => serde_json::from_str::<Retired>(body).is_ok_and(|r| r.busy),
        PUSH_FORGE => answer_of(body) == Push::Busy,
        _ => false,
    }
}

fn answer_of(body: &str) -> Push {
    serde_json::from_str::<Pushed>(body)
        .map(|p| p.outcome)
        .unwrap_or_default()
}

impl Decide {
    fn unchanged(&self, input: &Input<'_, Kept, Config>, wake: Option<u64>) -> Decision<Kept> {
        let due = next_due(&input.carried.carry(), input.now_ms);
        Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: [wake, due].into_iter().flatten().min(),
        }
    }

    /// Whether this wake is a cause to read the forge: a hand-off, a forge delivery, or a due this
    /// task armed. A land-ref move and a process's first read are the observe's to see.
    fn reads_the_forge(&self, input: &Input<'_, Kept, Config>, handed: bool) -> bool {
        let due = |at: u64| at != 0 && at <= input.now_ms;
        handed
            || input
                .delivered
                .iter()
                .any(|d| d.starts_with(FORGE_DELIVERY))
            || input
                .carried
                .repos
                .values()
                .any(|rc| due(rc.look_at_ms) || due(rc.retry_at_ms))
    }

    fn observe(&self, input: &Input<'_, Kept, Config>, handed: bool) -> Decision<Kept> {
        let ask = ObserveIn {
            read: self.reads_the_forge(input, handed),
            spent: input
                .carried
                .repos
                .iter()
                .filter(|(_, rc)| rc.spent)
                .map(|(name, _)| name.clone())
                .collect(),
            tracked: input
                .carried
                .repos
                .iter()
                .flat_map(|(repo, rc)| rc.told.open_topics(repo))
                .collect(),
        };
        let mut decision = self.unchanged(input, None);
        decision.effects.push(Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: serde_json::to_string(&ask).unwrap_or_default(),
            deadline_ms: OBSERVE_DEADLINE_MS,
        }));
        decision
    }

    /// The acts as requests, each remembered as asked.
    fn stepped(
        &self,
        input: &Input<'_, Kept, Config>,
        next: Carry,
        acts: Vec<Act>,
    ) -> Decision<Kept> {
        let mut kept = input.carried.with(next);
        kept.asked
            .retain(|_, f| f.at_ms + ASKED_KEPT_MS > input.now_ms);
        for act in &acts {
            let repo = serde_json::from_str::<Pub>(&act.input)
                .map(|p| p.repo)
                .unwrap_or_default();
            kept.asked.insert(
                flight_key(&act.effect, &act.input),
                Flight {
                    repo,
                    effect: act.effect.clone(),
                    at_ms: input.now_ms,
                },
            );
        }
        let due = next_due(&kept.carry(), input.now_ms);
        Decision {
            effects: acts
                .into_iter()
                .map(|a| {
                    Effect::Request(Request {
                        deadline_ms: deadline_of(&a.effect),
                        name: a.effect,
                        key: a.key,
                        input: a.input,
                    })
                })
                .collect(),
            carry: kept,
            next_wake_ms: due,
        }
    }

    /// `decision`, with the backoff a failure arms; a success that asks nothing more ends the run.
    fn backed_off(mut decision: Decision<Kept>, failed: bool, now_ms: u64) -> Decision<Kept> {
        if failed {
            decision.carry.failures = decision.carry.failures.saturating_add(1);
            if let Some(at) = decider::retry_at_ms(decision.carry.failures, now_ms) {
                decision.next_wake_ms = Some(decision.next_wake_ms.map_or(at, |w| w.min(at)));
            }
        } else if decision.effects.is_empty() {
            decision.carry.failures = 0;
        }
        decision
    }

    fn observed(&self, input: &Input<'_, Kept, Config>, body: &str) -> Decision<Kept> {
        let Ok(Observed {
            snapshot: mut snap,
            local,
        }) = serde_json::from_str::<Observed>(body)
        else {
            eprintln!("{NAME}: observe answered something that is not a snapshot");
            return Self::backed_off(self.unchanged(input, None), true, input.now_ms);
        };
        let facts = match input.facts {
            Ok(f) => f,
            Err(why) => {
                eprintln!("{NAME}: the store's facts are unknown: {why}");
                return Self::backed_off(self.unchanged(input, None), true, input.now_ms);
            }
        };
        let local: Vec<String> = if local.is_empty() {
            snap.repos.keys().cloned().collect()
        } else {
            local
        };
        let holds = match facts.read(BATCHES).and_then(|l| holding(l, &local)) {
            Ok(h) => h,
            Err(why) => {
                eprintln!("{NAME}: the open rounds are unknown: {why}");
                return Self::backed_off(self.unchanged(input, None), true, input.now_ms);
            }
        };
        let mut flying = match facts.read(OPEN_EFFECTS).and_then(flying) {
            Ok(f) => Some(f),
            Err(why) => {
                eprintln!("{NAME}: the effects in flight are unknown: {why}");
                None
            }
        };
        for flight in input.carried.asked.values() {
            if let Some(f) = flying.as_mut() {
                f.entry(flight.repo.clone())
                    .or_default()
                    .push(flight.effect.clone());
            }
        }
        for (name, repo) in &mut snap.repos {
            repo.round_holds_hypervisor = holds;
            repo.in_flight = flying.as_mut().map(|f| f.remove(name).unwrap_or_default());
        }
        let policy = &input.config.policy;
        let (mut next, acts) = decide_with(policy, &input.carried.carry(), &snap);
        for (name, repo) in &snap.repos {
            let mut rc = next.repos.get(name).cloned().unwrap_or_default();
            rc.look_at_ms = look_in_s(policy, &rc, repo).map_or(0, |s| input.now_ms + s * 1000);
            if !repo.kept {
                rc.retry_at_ms = 0;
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
        let unread = snap
            .repos
            .values()
            .any(|r| !r.kept && (r.unanswered || r.fetch_error.is_some()));
        Self::backed_off(self.stepped(input, next, acts), unread, input.now_ms)
    }

    fn answered(
        &self,
        input: &Input<'_, Kept, Config>,
        asked: &Asked,
        outcome: &Answer,
    ) -> Decision<Kept> {
        let lost = matches!(
            outcome,
            Answer::TimedOut {
                lost_at_restart: true
            }
        );
        let name = asked.name.as_str();
        let mut decision = match (name, outcome) {
            (OBSERVE, Answer::Succeeded(body)) => self.observed(input, body),
            (OBSERVE, _) => {
                eprintln!("{NAME}: observe did not succeed: {outcome:?}");
                Self::backed_off(self.unchanged(input, None), outcome.failed(), input.now_ms)
            }
            (effect, _) if EFFECTS.contains(&effect) => {
                let Ok(p) = serde_json::from_str::<Pub>(&asked.input) else {
                    return self.unchanged(input, None);
                };
                let (ok, body) = match outcome {
                    Answer::Succeeded(body) => (true, body.clone()),
                    Answer::Failed(why) => (false, why.clone()),
                    Answer::TimedOut { .. } if lost => (false, LOST_AT_RESTART.to_string()),
                    Answer::Shadowed => (false, task_names::SHADOWED.to_string()),
                    Answer::TimedOut { .. } => {
                        (false, format!("timed out after {} ms", deadline_of(effect)))
                    }
                };
                let (mut next, acts) = on_outcome(
                    &input.carried.carry(),
                    effect,
                    ok,
                    &body,
                    &p,
                    input.now_ms / 1000,
                );
                let waiting = busy(effect, ok, &body);
                if waiting {
                    let mut rc = next.repos.get(&p.repo).cloned().unwrap_or_default();
                    // A busy queue lock has no event of its own, and is soon free.
                    rc.retry_at_ms = input.now_ms + MIN_GAP_MS;
                    store(&mut next, &p.repo, rc);
                }
                let dropped = effect == PUSH_FORGE && ok && answer_of(&body) == Push::Dropped;
                let mut stepped = self.stepped(input, next, acts);
                if dropped {
                    // The plan is stale: the repository is read again at once.
                    stepped
                        .effects
                        .push(self.observe(input, true).effects.remove(0));
                }
                Self::backed_off(stepped, outcome.failed(), input.now_ms)
            }
            _ => self.unchanged(input, None),
        };
        decision
            .carry
            .asked
            .remove(&flight_key(&asked.name, &asked.input));
        decision
    }
}

impl Decider for Decide {
    type State = Kept;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Map("repos"), Row::Map("asked")];
    const WATCHES: &'static [Watch] = &[
        Watch::UnderTo(Root::Run, "", 0),
        Watch::UnderTo(Root::Run, "stack-conflict", 0),
        Watch::RepoMap,
        Watch::EachRepo(Root::Queue, ""),
    ];
    const TOPICS: &'static [&'static str] = &["ref/@land", "world/state", "stop/#"];
    const DELIVERS_KEYS: bool = true;
    const FORGE: &'static [ForgeKind] = &[ForgeKind::PullRequest, ForgeKind::Push];
    const HEARS: &'static [&'static str] = &[PUBLISH_WANTED];

    fn min_gap_ms(_: &Config) -> u64 {
        MIN_GAP_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let pinned = KEYS
            .iter()
            .map(|k| values.get(k).map(|v| (k.to_string(), v.to_string())))
            .collect::<Result<_, _>>()?;
        Ok(Config::new(pinned))
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Kept, Config>) -> Decision<Kept> {
        match input.event {
            Event::Woke => self.observe(input, false),
            Event::Heard { tag, .. } if tag == PUBLISH_WANTED => self.observe(input, true),
            Event::Heard { .. } => self.unchanged(input, None),
            Event::Answered { asked, outcome } => self.answered(input, asked, outcome),
        }
    }
}

#[cfg(test)]
mod tests;
