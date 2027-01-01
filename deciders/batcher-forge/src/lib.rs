//! What `batcher.forge` decides: its batch state machine per `queue` repository, the state it
//! carries and the effects it asks for. It does no input or output; `worker-git` runs its
//! requests.

use std::collections::{BTreeMap, BTreeSet};

use batcher_pure::{core, cut};
use serde::{Deserialize, Serialize};
use task_names::{Act, EventKindTag};

use crate::batcher_local::{
    blocked_of, conflict_note, conflict_streak, digest, forget_notes, left_out_note, select_split, table_step, Assembled, Leg, Policy,
    CONFLICT_EJECT_ROUNDS, HELD_KEYS,
};

pub use crate::batcher_local::Member;

mod decide;
pub use decide::*;

pub const NAME: &str = "batcher.forge";
pub const STREAM: &str = crate::queue_step::BATCHER_FORGE_STREAM;
pub const TICK: EventKindTag = "batcher.forge.tick";
pub const STATE: EventKindTag = "batcher.forge.state";
/// The hand-off of an open batch PR's settlement to `queue.step`, on its stream.
pub const SETTLE_WANTED: EventKindTag = crate::queue_step::SETTLE_WANTED;
pub const OBSERVE: &str = "batcher.forge.observe";
pub const ARM: &str = "batcher.forge.arm";
pub const FETCH: &str = "batcher.forge.fetch";
pub const ASSEMBLE: &str = "batcher.forge.assemble";
pub const WITHDRAW: &str = "batcher.forge.withdraw";
pub const SHOTS: &str = "batcher.forge.shots";
pub const BATCH_OPEN: &str = "batcher.forge.batch_open";
pub const TELL: &str = "batcher.forge.tell";
/// Raises the repository's batcher condition with the leg's `why`, or clears it when that is empty.
pub const CONDITION: &str = "batcher.forge.condition";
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
    (TELL, 30_000),
    (CONDITION, 30_000),
    (VERDICT_WRITE, 5_000),
    (NOTE_LEFT_OUT, 60_000),
];
pub const EMITS: &[EventKindTag] = &[SETTLE_WANTED];
pub const EFFECTS: &[&str] = &[
    unit_model::UNIT_FACTS,
    OBSERVE,
    ARM,
    FETCH,
    ASSEMBLE,
    WITHDRAW,
    SHOTS,
    BATCH_OPEN,
    TELL,
    CONDITION,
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

/// A repository's open batch as the store records it; `pr` is 0 until it has one.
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
    /// Filled from the store's open rounds when the observe is answered.
    pub open_batch: Option<Batch>,
    pub branch_tips: BTreeMap<String, String>,
    pub base_sha: String,
    /// `confirm_base` agreed the base is what the cut was assembled on.
    pub base_confirmed: bool,
    /// Commits on the assembled head that belong to no member (`foreign_beads`).
    pub foreign: Vec<String>,
    /// Beads the pool read kept out of the pool, with why.
    #[serde(default)]
    pub left_out: Vec<cut::LeftOut>,
    /// Blockers whose standing in-force condition is due to be cleared.
    #[serde(default)]
    pub conditions_over: Vec<String>,
    /// The effects of this task asked for this repo and not yet answered; `None` when the
    /// decider could not say.
    #[serde(default)]
    pub in_flight: Option<Vec<String>>,
}

/// One repository as the observe read it. The pool's tips are the sifted ones: a forge cut asks no sift.
pub fn observed_repo(
    certified: Vec<core::Member>,
    left_out: Vec<cut::LeftOut>,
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
    /// The pool as `batcher.local`'s cut reads it.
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
    /// The members, tips or base of a round held for another open changed.
    RoundChanged,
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
    (State::Opening, Trigger::RoundChanged, State::Idle),
    (State::Opening, Trigger::BatchOpened, State::Open),
    (State::Open, Trigger::BatchSettled, State::Idle),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCarry {
    pub state: State,
    pub round_key: Option<String>,
    pub base_moved: Option<(String, u64)>,
    /// Per member: the tip it conflicted at and the cuts running it has at that tip.
    #[serde(deserialize_with = "stored_streaks")]
    pub conflict_streaks: BTreeMap<String, (String, u32)>,
    /// Round keys whose cut assembled nothing: not re-cut until the pool changes.
    #[serde(default)]
    pub held_keys: Vec<String>,
    /// Per member: the key and tip of the merge conflict last noted on it, so one is noted once.
    #[serde(default)]
    pub conflict_noted: BTreeMap<String, (String, String)>,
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
    /// The selection key of the round in hand.
    #[serde(default)]
    pub selected: String,
    /// The selection key and base of a round whose open was refused: not cut again while both hold.
    #[serde(default)]
    pub refused: Option<(String, String)>,
    /// Per member a refusal is for: how often running it has not been sent back.
    #[serde(default)]
    pub unsent_back: BTreeMap<String, u32>,
    /// The open of the round in hand failed: it is asked again on this round, never cut again.
    #[serde(default)]
    pub holding: bool,
    /// Set from a failed open until a batch opens.
    #[serde(default)]
    pub stuck: Option<Stuck>,
    /// The `why` of a condition write that did not land, written again at the next observe.
    #[serde(default)]
    pub unwritten: Option<String>,
}

/// What has been said of the failures since the last opened batch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stuck {
    /// The errors that have had their red verdict and message.
    pub said: Vec<String>,
    /// Those whose message was not delivered.
    pub untold: BTreeSet<String>,
}

/// A carry may hold a bare count, whose tip is unknown: it matches none, so the next conflict
/// counts afresh.
fn stored_streaks<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, (String, u32)>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        AtTip(String, u32),
        Bare(u32),
    }
    let stored = BTreeMap::<String, Stored>::deserialize(d)?;
    Ok(stored
        .into_iter()
        .map(|(id, s)| match s {
            Stored::AtTip(tip, n) => (id, (tip, n)),
            Stored::Bare(n) => (id, (String::new(), n)),
        })
        .collect())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub repos: BTreeMap<String, RepoCarry>,
}

/// What `batch_open` answers: the PR it opened and the round head it opened it at, or why it
/// opened nothing: members that moved since the round was built, or a refusal that would recur.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opened {
    #[serde(default)]
    pub pr: String,
    #[serde(default)]
    pub head: String,
    #[serde(default)]
    pub moved: Vec<String>,
    #[serde(default)]
    pub refused: Option<Refused>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    pub why: String,
    /// Each member the refusal is for, with the reason it is sent back with.
    #[serde(default)]
    pub carriers: BTreeMap<String, String>,
}

/// A repository's open batch as the store records it, or why the store could not say.
pub type Recorded<'a> = Result<Option<&'a Batch>, &'a str>;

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

    /// The round's batch: adopted when `open` is its batch with a PR, waited on while that batch
    /// has none or the store cannot say, otherwise asked for.
    fn open(&mut self, open: Recorded) {
        let open = match open {
            Ok(open) => open,
            Err(why) => {
                eprintln!("{NAME} {}: the open is not asked for while the store cannot say which batch is open: {why}", self.repo);
                return;
            }
        };
        match open.filter(|b| same_members(&self.rc.members, b.members.iter().map(String::as_str)))
        {
            Some(b) if b.pr != 0 => {
                self.adopt(b.pr, &b.head);
                self.shots(Opened {
                    pr: b.pr.to_string(),
                    head: b.head.clone(),
                    ..Opened::default()
                });
            }
            Some(_) => {}
            None => {
                let key = format!(
                    "{}:{}",
                    self.repo,
                    digest(self.rc.round_key.as_deref().unwrap_or_default())
                );
                self.acts.push(Leg { key, ..self.leg() }.act(BATCH_OPEN));
            }
        }
    }

    fn settle_wanted(&mut self, pr: u64, head: &str) {
        let input = serde_json::json!({ "repo": self.repo, "pr": pr, "head": head }).to_string();
        self.acts
            .push(Act::new(SETTLE_WANTED, format!("{}:{pr}", self.repo)).with_input(input));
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
            conflict_noted: kept.conflict_noted,
            held_keys: kept.held_keys,
            left_noted: kept.left_noted,
            refused: kept.refused,
            unsent_back: kept.unsent_back,
            stuck: kept.stuck,
            unwritten: kept.unwritten,
            ..RepoCarry::default()
        };
    }

    /// The open batch holding this round's members; its `pr` is 0 until it has one.
    fn recorded<'r>(&self, repo: &'r Repo) -> Option<&'r Batch> {
        repo.open_batch
            .as_ref()
            .filter(|b| same_members(&self.rc.members, b.members.iter().map(String::as_str)))
    }

    /// The effect the state waits on, when the decider knows none is in flight for the repo.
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
        if let Some(why) = self.rc.unwritten.take() {
            self.condition(&why);
        }
        // Ahead of `unsent`: a PR opened just before a restart is adopted, not cut again.
        // A record with no PR is an open cut short, not one to adopt.
        if self.rc.state == State::Opening {
            if let Some(b) = self.recorded(repo).filter(|b| b.pr != 0) {
                self.adopt(b.pr, &b.head);
            }
        }
        if self.rc.state == State::Opening && self.rc.holding {
            if !enabled {
                self.go(Trigger::RoundChanged);
                self.reset();
            } else if self.reopen(policy, repo) {
                return;
            }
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
                // Cut now: the pool may have had its last wake already.
                if enabled {
                    self.idle(policy, repo);
                }
            }
            _ => {}
        }
    }

    fn batch_opened(&mut self) {
        self.go(Trigger::BatchOpened);
        self.rc.holding = false;
        self.unstick();
    }

    /// A batch the store holds, whose open never answered: `queue.step` is told of it here or not at all.
    fn adopt(&mut self, pr: u64, head: &str) {
        self.batch_opened();
        self.settle_wanted(pr, head);
    }

    fn unstick(&mut self) {
        if self.rc.stuck.take().is_some() {
            self.condition("");
        }
    }

    /// Asks the open of the held round again. False once the round would differ and is dropped.
    fn reopen(&mut self, policy: &Policy, repo: &Repo) -> bool {
        match &repo.open_batch {
            // A record with no PR refuses a second open until `queue.step` has swept it.
            Some(b) if b.pr == 0 => {
                self.settle_wanted(b.pr, &b.head);
                return true;
            }
            Some(_) => {}
            None => {
                let same = select_split(&repo.local(), policy.max_members)
                    .0
                    .is_ok_and(|(_, key)| key == self.rc.selected)
                    && repo.base_sha == self.rc.base;
                if same {
                    if repo
                        .in_flight
                        .as_ref()
                        .is_some_and(|f| !f.iter().any(|e| e == BATCH_OPEN))
                    {
                        self.open(Ok(None));
                    }
                    return true;
                }
            }
        }
        self.go(Trigger::RoundChanged);
        self.reset();
        false
    }

    /// The round is kept. An error not yet said since the last opened batch gets a red verdict
    /// and a message; the condition is raised every time, so a lost write is made up.
    fn failed_open(&mut self, why: &str) {
        let stuck = self.rc.stuck.get_or_insert_default();
        let new = !stuck.said.iter().any(|s| s == why);
        let untold = stuck.untold.remove(why);
        if new {
            stuck.said.push(why.into());
            let over = stuck.said.len().saturating_sub(HELD_KEYS);
            stuck.said.drain(..over);
            self.verdict("red", why);
        }
        if new || untold {
            self.tell(self.rc.members.clone(), why, true);
        }
        self.condition(why);
        self.rc.holding = true;
    }

    fn condition(&mut self, why: &str) {
        self.rc.unwritten = None;
        self.acts.push(
            Leg {
                key: format!("{}:{}", self.repo, digest(why)),
                why: why.into(),
                ..Leg::on(self.repo)
            }
            .act(CONDITION),
        );
    }

    fn idle(&mut self, policy: &Policy, repo: &Repo) {
        // An open batch means no cut; its settlement is queue.step's.
        if let Some(b) = &repo.open_batch {
            // Opened by hand or by an open whose answer was lost: either way a batch is open.
            if b.pr != 0 {
                self.unstick();
            }
            self.go(Trigger::OpenBatch);
            self.settle_wanted(b.pr, &b.head);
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
                .map(|m| cut::LeftOut {
                    id: m.id.clone(),
                    tip: m.tip.clone(),
                    cause: cut::Cause::RoundHeld { key: key.clone() },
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
            Ok((pool, key))
                if !self.rc.held_keys.contains(&key)
                    && !self
                        .rc
                        .refused
                        .as_ref()
                        .is_some_and(|(k, b)| *k == key && *b == repo.base_sha) =>
            {
                self.go(Trigger::Cut);
                self.rc.selected = key.clone();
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

    fn outcome(&mut self, effect: &str, ok: bool, body: &str, leg: &Leg, open: Recorded) {
        let lost = !ok && body == task_names::LOST_AT_RESTART;
        match (self.rc.state, effect) {
            (State::Assembling, ASSEMBLE) if lost => self.acts.push(leg.act(effect)),
            (State::Opening, BATCH_OPEN) if lost => self.open(open),
            (_, WITHDRAW) if lost && !leg.members.is_empty() => self.acts.push(leg.act(effect)),
            // The refusal is met and the send-back asked again; one that keeps failing is told.
            (_, WITHDRAW) if !ok && !leg.members.is_empty() => {
                self.rc.refused = None;
                let failed = self.rc.unsent_back.entry(leg.bead.clone()).or_default();
                *failed += 1;
                if *failed == 2 {
                    let why = format!("{} could not be sent back: {}", leg.bead, body.trim());
                    self.tell(leg.members.clone(), &why, false);
                }
            }
            (_, WITHDRAW) if !leg.members.is_empty() => {
                self.rc.unsent_back.remove(&leg.bead);
            }
            // The member is still in the pool and its cut is held: cut again, so it is asked again.
            (_, WITHDRAW) if !ok => {
                eprintln!("{NAME} {}: {} not sent back, tried again: {body}", self.repo, leg.bead);
                self.rc.held_keys.retain(|k| *k != leg.round_key);
            }
            // Untold, a failed open is told at its next failure; a refusal is met and told again.
            (_, TELL) if !ok => match self.rc.stuck.as_mut() {
                Some(stuck) if leg.retried => {
                    stuck.untold.insert(leg.why.clone());
                }
                _ => self.rc.refused = None,
            },
            (_, CONDITION) if !ok => self.rc.unwritten = Some(leg.why.clone()),
            // Whether it ran is unknown, so it is no refusal: a leg's end is read through `unit.facts`.
            _ if lost => {}
            (State::Assembling, ASSEMBLE) => {
                let a: Assembled = if ok {
                    serde_json::from_str(body).unwrap_or_default()
                } else {
                    Assembled::default()
                };
                self.assembled(a, leg, ok, open);
            }
            (State::Opening, BATCH_OPEN) => {
                let o: Opened = if ok {
                    serde_json::from_str(body).unwrap_or_default()
                } else {
                    Opened::default()
                };
                if let Some(refused) = o.refused {
                    self.go(Trigger::MovedOrForeign);
                    self.refused(refused);
                } else if !o.moved.is_empty() {
                    self.go(Trigger::MovedOrForeign);
                    self.verdict("red", &refused_moved(&o.moved));
                    self.reset();
                } else if o.pr.is_empty() && body == task_names::SHADOWED {
                    self.go(Trigger::MovedOrForeign);
                    self.verdict("red", body);
                    self.reset();
                } else if o.pr.is_empty() {
                    self.failed_open(body.trim());
                } else {
                    self.batch_opened();
                    if let Ok(pr) = o.pr.parse() {
                        self.settle_wanted(pr, &o.head);
                    }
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

    /// The members a refusal is for go back; one that names none is told to the Concierge. Either
    /// way this round is not cut again until it would differ.
    fn refused(&mut self, refused: Refused) {
        self.verdict("red", &refused.why);
        self.rc.refused = Some((self.rc.selected.clone(), self.rc.base.clone()));
        let members = std::mem::take(&mut self.rc.members);
        let mut named = false;
        for (id, tip) in &members {
            let Some(why) = refused.carriers.get(id) else {
                continue;
            };
            named = true;
            self.acts.push(
                Leg {
                    bead: id.clone(),
                    key: format!("{id}:{tip}"),
                    why: why.clone(),
                    members: vec![(id.clone(), tip.clone())],
                    ..Leg::on(self.repo)
                }
                .act(WITHDRAW),
            );
        }
        if !named {
            self.tell(members, &refused.why, false);
            self.rc.stuck.get_or_insert_default();
        }
        if self.rc.stuck.is_some() {
            self.condition(&refused.why);
        }
        self.reset();
    }

    fn tell(&mut self, members: Vec<(String, String)>, why: &str, retried: bool) {
        self.acts.push(
            Leg {
                key: format!("{}:{}", self.repo, self.now_ms),
                members,
                why: why.into(),
                retried,
                ..Leg::on(self.repo)
            }
            .act(TELL),
        );
    }

    fn assembled(&mut self, a: Assembled, leg: &Leg, ok: bool, open: Recorded) {
        if !a.base.is_empty() && self.rc.base_moved.as_ref().map(|b| &b.0) != Some(&a.base) {
            self.rc.base_moved = Some((a.base.clone(), self.now_ms));
        }
        let mut kept = Vec::new();
        for (id, tip) in &a.conflicts {
            let prev = self
                .rc
                .conflict_streaks
                .get(id)
                .map(|(t, n)| (t.as_str(), *n));
            let streak = conflict_streak(prev, tip);
            let with_base = a.base_conflicts.contains(id);
            if with_base || streak >= CONFLICT_EJECT_ROUNDS {
                self.rc.conflict_streaks.remove(id);
                self.rc.conflict_noted.remove(id);
                let version = leg.versions.get(id).copied().unwrap_or_default();
                self.acts.push(
                    Leg {
                        bead: id.clone(),
                        key: format!("{id}:{version}"),
                        why: match with_base {
                            true => "does not merge with the base".into(),
                            false => format!("conflicted with the round {streak} cuts running"),
                        },
                        round_key: leg.round_key.clone(),
                        conflict: a.details.get(id).cloned().unwrap_or_default(),
                        versions: [(id.clone(), version)].into(),
                        ..Leg::on(self.repo)
                    }
                    .act(WITHDRAW),
                );
            } else {
                self.rc
                    .conflict_streaks
                    .insert(id.clone(), (tip.clone(), streak));
                kept.push((id.clone(), tip.clone()));
            }
        }
        self.acts.extend(
            conflict_note(
                self.repo,
                &mut self.rc.conflict_noted,
                &kept,
                &a.details,
                &leg.below,
            )
            .map(|leg| leg.act(NOTE_LEFT_OUT)),
        );
        for (id, _) in &a.merged {
            self.rc.conflict_streaks.remove(id);
            self.rc.conflict_noted.remove(id);
        }
        let key = core::round_key(&a.merged);
        if a.merged.is_empty() || self.rc.held_keys.contains(&key) {
            if ok && !self.rc.held_keys.contains(&leg.round_key) {
                self.rc.held_keys.push(leg.round_key.clone());
                let over = self.rc.held_keys.len().saturating_sub(HELD_KEYS);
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
        self.open(open);
    }
}

/// The red verdict of an open refused because `moved` changed since the round was built.
pub fn refused_moved(moved: &[String]) -> String {
    format!(
        "refused to open — {} changed since the round was built (new patches); rebuild and retest",
        moved.join(", ")
    )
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

/// The observe's answer decided against the carry under the pinned policy.
fn decide_with(policy: &Policy, carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    let (mut next, mut acts) = (carry.clone(), vec![]);
    for (name, repo) in &snap.repos {
        let mut m = Machine {
            repo: name,
            rc: carry.repos.get(name).cloned().unwrap_or_default(),
            acts: vec![],
            now_ms: snap.now_ms,
        };
        m.observe(policy, snap.enabled, repo);
        m.rc.blocked = blocked_of(&repo.local());
        store(&mut next, name, m.rc);
        acts.extend(m.acts);
    }
    (next, acts)
}

/// The answer to one of its effects, decided against the carry; `open` is the repo's open batch
/// the store records, which an open about to be asked for may already be.
fn on_outcome(
    carry: &Carry,
    effect: &str,
    ok: bool,
    body: &str,
    leg: &Leg,
    now_ms: u64,
    open: Recorded,
) -> (Carry, Vec<Act>) {
    let mut next = carry.clone();
    if effect == NOTE_LEFT_OUT {
        if !ok {
            let rc = next.repos.entry(leg.repo.clone()).or_default();
            if leg.append {
                forget_notes(&mut rc.conflict_noted, &leg.why);
            } else {
                rc.left_noted.clear();
            }
        }
        return (next, vec![]);
    }
    let mut m = Machine {
        repo: &leg.repo,
        rc: carry.repos.get(&leg.repo).cloned().unwrap_or_default(),
        acts: vec![],
        now_ms,
    };
    m.outcome(effect, ok, body, leg, open);
    let acts = m.acts;
    store(&mut next, &leg.repo, m.rc);
    (next, acts)
}
