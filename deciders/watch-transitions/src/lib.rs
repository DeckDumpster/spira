//! # watch.transitions — the wait at every lifecycle state
//!
//! On each pass (a wake the row declares, or the first moment a bound it waits on lapses): judge
//! the lifecycle control store's dwell (the authority on bead state) and the release machine
//! records, and, when what it tables has changed since the last line written, log one line to
//! the `transitions` log (`run/transitions.log`, the `transitions` row of `spira/watchers`, read on demand with
//! `watchd tail transitions`) that tables, for READY, WORKING, SUBMITTED, CERTIFIED, IN_DELIVERY,
//! REWORK and ask-held work, the count, the oldest age and the p50/p90 age; and per repo the
//! time since its last Claim, Submit, Cut (a round taking a member: the bead's `Deliver`),
//! Delivered, and, for the release repo, release activation. A change is a row's beads, a
//! newer last event or activation, a clause of the line, or the set of OVER rows or stalls; ages
//! growing and an event leaving the dwell window are not.
//!
//! A state that holds work and has seen no exit transition inside its bound is a STALL: a
//! `P0 STALL` condition carrying its evidence, held once per episode per edge and scope
//! (`law-repeating-conditions-escalate-once`) and cleared when it drains. The edges and their
//! keys:
//!
//! - WORKING→SUBMITTED: WORKING ≥ `SPIRA_TRANSITIONS_WORKING_MIN`, and the scope has held
//!   WORKING work for `SPIRA_TRANSITIONS_SUBMIT_BOUND` seconds with no Submit. The wait counts
//!   only while the scope holds WORKING work, from the later of its last Submit and the start of
//!   that spell; a bead reclaimed and claimed again does not restart it.
//! - SUBMITTED→IN_DELIVERY: the oldest SUBMITTED or CERTIFIED bead waiting for a cut has itself waited `SPIRA_TRANSITIONS_CUT_BOUND` (a SUBMITTED bead whose gate is queued behind full gate slots, backed off by the landing pass, or running inside `SPIRA_GATE_TIMEOUT`, is not waiting, nor is one whose queued non-express gate job a host round holds back, and a SUBMITTED or CERTIFIED bead whose unlanded prerequisite (its row's `blocked_by`, or the batcher's refusal) is itself WORKING, SUBMITTED, CERTIFIED or IN_DELIVERY is waiting on it, not uncovered (the rule is `watcher_pure::dependency`, shared with `watch.throughput`; an idle prerequisite does not excuse the wait, and the page names it and its state)), fewer rounds are open on the repo than `SPIRA_ROUND_MAX_OPEN`, and no Delivered inside the bound. A bead waiting behind a full set of open rounds is queued, not stalled, and the round that just closed has not been closed that long. A held bead, and one whose tip is already on the landing ref, is not waiting and is left out of the SUBMITTED and CERTIFIED rows.
//! - SUBMITTED→LANDED: a SUBMITTED or CERTIFIED bead of a repo whose land mode is `pr` is judged by its pull request (the landing task's read, `landing::PrRead`), not by a gate or a cut. Checks queued or running page nothing while the landing task is observing (inside `SPIRA_TRANSITIONS_TASK_BOUND`); red checks page after the same bound, or at once when the landing task is not observing (it sends a red pull request back to rework itself); no pull request, an unread, green or merged one not recorded landed pages after `SPIRA_TRANSITIONS_PR_BOUND`, counted from the read's `since` (from submission without a read). A bead the landing task holds behind another branch's open pull request pages nothing while the landing task is observing and that branch's bead is live; otherwise it pages after the same bound, naming the pull request. Unowned, and not tested against Delivered.
//! - IN_DELIVERY→LANDED: the oldest IN_DELIVERY work older than `SPIRA_TRANSITIONS_DELIVER_BOUND` and no Delivered inside it;
//!   a bead seen to leave IN_DELIVERY for good counts as Delivered.
//! - LANDED→ACTIVATED: the release repo (`SPIRA_TRANSITIONS_RELEASE_REPO`) landed a commit the
//!   release `SPIRA_RELEASES/current` names and the newest activated release both lack, and the oldest such landing is older than `SPIRA_TRANSITIONS_ACTIVATE_BOUND`.
//! - ASK→ANSWERED: an ask held unanswered longer than `SPIRA_TRANSITIONS_ASK_BOUND`.
//!
//! A stall pages only when its edge's owner is not acting on it: the owner's heartbeat
//! (`Snapshot::owners`) is older than `SPIRA_TRANSITIONS_HEARTBEAT_BOUND`, was never seen, or
//! carries a failed action. An owner beating with nothing failed is handling the expiry itself
//! (the round driver abandoning a stalled pass, a requeue sweep), and the table line says so
//! without waking anyone. IN_DELIVERY→LANDED has an owner heartbeat (the progress retained on `round/`, whose `stalled:` detail is `round-vm`'s own expiry report). ASK→ANSWERED, WORKING→SUBMITTED, SUBMITTED→IN_DELIVERY and LANDED→ACTIVATED are owned by a runtime task's pulse (`TASK_OWNERS`): quiet only when its earliest owed wake is overdue past `SPIRA_TRANSITIONS_TASK_BOUND`, a task owed none being idle; a standing `rounds-pace/<repo>/pause` is the cut's failed action; an edge bound is at most two hours and longer than that window (`bounds_fit_owners`).
//!
//! Each edge is judged per repo, and over all repos together (scope `*`) where no one repo is
//! stalled on it. A store or release
//! record that cannot be read is held as `P0 BLIND`, and the period's table line says BLIND:
//! never an all-clear (`law-absence-needs-a-positive-control`). An observe that could not finish
//! (cut at its bound, or timed out, in a part that is no store read) is held as BLIND only once no
//! observe has answered for `SPIRA_RECONCILER_GRACE_SECS` since the first such one, and it wakes at
//! that moment; until then it is a `WAIT BLIND` line in the log and keeps what it held. Inside an activation's store-restart window
//! (`SPIRA_ACTIVATION_STORE_BOUND`), judged at the observe's request or its outcome, an unreadable
//! store, a failed observe and a timed-out one are a `WAIT BLIND` line in the log only, as is an
//! unreadable store under a live maintenance. A BLIND or maintenance line is written when its
//! text differs from the last line written.
//!
//! What stands is held on `watch/transitions/<repo>`, scope `*` and the
//! store's own blindness as `all`: undated asks, rows over their bound, then stalls, each in the
//! words it was first said with. A pass that cannot read keeps what it held and adds BLIND, subject
//! to that grace.

//!
//! It does no input or output. A wake asks the observe (`watch.transitions.observe`, run by
//! `worker-git`) for what lies outside the store: the release records, the scheduler, and git on the
//! tips and landed commits of the dwell the wake was handed. The dwell, the rows' `blocked_by` and the
//! open rounds are declared store reads, and the batchers' refusals and the landing task's pull request
//! reads are their carries, declared facts. The dwell is asked with the window and `--landed-after`
//! the carry holds; the observe's answer carries the release records' value and judges nothing
//! until the dwell was asked with it. An observe that fails or times out is followed by
//! `watch.transitions.unanswered`, which reads the activation window, the maintenance and the
//! observe's phase marker. The log line and the publish are requests.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use conditions::{resend, Change, Published, Standing};
use decider::{
    Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Values, PUBLISH,
};
use serde::{Deserialize, Serialize};
pub use watcher_pure::activation::Activation;
use watcher_pure::dependency;
use watcher_pure::iso8601::stamp as iso8601;

pub use crate::row_hysteresis::GRACE_KEY;
pub use crate::watch_throughput::{Halt, Maintenance};

pub const NAME: &str = "watch.transitions";
pub const STREAM: &str = "watch.transitions";
pub const TICK: &str = "watch.transitions.tick";
pub const STATE: &str = "watch.transitions.state";
pub const OBSERVE: &str = "watch.transitions.observe";
pub const LOG_APPEND: &str = "watch.transitions.log_append";
pub const UNANSWERED: &str = "watch.transitions.unanswered";
pub const EFFECTS: &[&str] = &[OBSERVE, LOG_APPEND, UNANSWERED, PUBLISH];
pub const KEYS: &[&str] = &[
    "SPIRA_TRANSITIONS_PERIOD",
    "SPIRA_TRANSITIONS_WORKING_MIN",
    "SPIRA_TRANSITIONS_SUBMIT_BOUND",
    "SPIRA_TRANSITIONS_CUT_BOUND",
    "SPIRA_TRANSITIONS_PR_BOUND",
    "SPIRA_GATE_TIMEOUT",
    "SPIRA_CERTIFY_PAR",
    "SPIRA_TRANSITIONS_DELIVER_BOUND",
    "SPIRA_TRANSITIONS_ACTIVATE_BOUND",
    "SPIRA_TRANSITIONS_ASK_BOUND",
    "SPIRA_TRANSITIONS_RELEASE_REPO",
    "SPIRA_TRANSITIONS_HEARTBEAT_BOUND",
    "SPIRA_TRANSITIONS_TASK_BOUND",
    "SPIRA_ROUND_MAX_OPEN",
    "SPIRA_RELEASES",
    "SPIRA_REPO_MAP",
    "SPIRA_ACTIVATION_STORE_BOUND",
    "SPIRA_RUN",
    GRACE_KEY,
    "SPIRA_HOME_REPO_SHIPS_RELEASE",
];
/// The period when the key does not resolve; the handler then refuses, so this only sizes the
/// row's declared cadence.
pub const DEFAULT_PERIOD_MS: u64 = 300_000;
pub const DEADLINE_MS: u64 = 30_000;

const TAG: &str = "transitions";
/// The states tabled, in flow order; `ASK` is the ask-held row, orthogonal to state.
pub const ROWS: [&str; 7] = [
    "READY",
    "WORKING",
    "SUBMITTED",
    "CERTIFIED",
    "IN_DELIVERY",
    "REWORK",
    "ASK",
];
/// The edges judged, in the order `stalls` judges them.
pub const EDGES: [&str; 6] = [
    "WORKING→SUBMITTED",
    CUT_EDGE,
    PR_EDGE,
    DELIVERY_EDGE,
    "LANDED→ACTIVATED",
    ASK_EDGE,
];
pub const ASK_EDGE: &str = "ASK→ANSWERED";
/// A pr-mode submission's wait for its pull request to land.
pub const PR_EDGE: &str = "SUBMITTED→LANDED";
/// All repos together, as a scope.
pub const ALL: &str = "*";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub period_s: u64,
    pub working_min: u64,
    pub submit_bound_s: u64,
    pub cut_bound_s: u64,
    pub pr_bound_s: u64,
    pub gate_timeout_s: u64,
    pub certify_par: u64,
    pub deliver_bound_s: u64,
    pub activate_bound_s: u64,
    pub ask_bound_s: u64,
    pub release_repo: String,
    pub ships_release: bool,
    pub heartbeat_bound_s: u64,
    pub task_bound_s: u64,
    pub round_max_open: u64,
    pub releases: std::path::PathBuf,
    pub repo_map: std::path::PathBuf,
    pub activation_bound_s: u64,
    pub run: std::path::PathBuf,
    pub grace_s: u64,
}

impl Config {
    /// The config each key's value `get` answers makes, refused naming the key whose value does
    /// not parse, a zero period, or bounds that do not fit their owners.
    pub fn read(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Config, String> {
        let text = |key: &str| get(key);
        let number = |key: &str| -> Result<u64, String> {
            let value = get(key)?;
            value
                .trim()
                .parse()
                .map_err(|e| format!("{key} = {value:?} does not parse: {e}"))
        };
        let period_s = number("SPIRA_TRANSITIONS_PERIOD")?;
        if period_s == 0 {
            return Err("SPIRA_TRANSITIONS_PERIOD must be at least 1".into());
        }
        let cfg = Config {
            period_s,
            working_min: number("SPIRA_TRANSITIONS_WORKING_MIN")?,
            submit_bound_s: number("SPIRA_TRANSITIONS_SUBMIT_BOUND")?,
            cut_bound_s: number("SPIRA_TRANSITIONS_CUT_BOUND")?,
            pr_bound_s: number("SPIRA_TRANSITIONS_PR_BOUND")?,
            gate_timeout_s: number("SPIRA_GATE_TIMEOUT")?,
            certify_par: number("SPIRA_CERTIFY_PAR")?,
            deliver_bound_s: number("SPIRA_TRANSITIONS_DELIVER_BOUND")?,
            activate_bound_s: number("SPIRA_TRANSITIONS_ACTIVATE_BOUND")?,
            ask_bound_s: number("SPIRA_TRANSITIONS_ASK_BOUND")?,
            release_repo: text("SPIRA_TRANSITIONS_RELEASE_REPO")?,
            ships_release: match text("SPIRA_HOME_REPO_SHIPS_RELEASE")?.trim() {
                "1" | "true" => true,
                "0" | "false" => false,
                o => return Err(format!("SPIRA_HOME_REPO_SHIPS_RELEASE = {o:?} is not a boolean")),
            },
            heartbeat_bound_s: number("SPIRA_TRANSITIONS_HEARTBEAT_BOUND")?,
            task_bound_s: number("SPIRA_TRANSITIONS_TASK_BOUND")?,
            round_max_open: number("SPIRA_ROUND_MAX_OPEN")?,
            releases: text("SPIRA_RELEASES")?.into(),
            repo_map: text("SPIRA_REPO_MAP")?.into(),
            activation_bound_s: number("SPIRA_ACTIVATION_STORE_BOUND")?,
            run: text("SPIRA_RUN")?.into(),
            grace_s: number(GRACE_KEY)?,
        };
        cfg.bounds_fit_owners()?;
        Ok(cfg)
    }

    /// Every edge bound is at most `MAX_BOUND_S`, and each task-owned edge outlasts its owner's
    /// silence window: otherwise the page would fire before a dead owner could be told from a slow one.
    pub fn bounds_fit_owners(&self) -> Result<(), String> {
        for edge in EDGES {
            let bound = self.bound(edge).unwrap_or(0);
            if bound > MAX_BOUND_S {
                return Err(format!(
                    "the {edge} bound {bound}s exceeds the {MAX_BOUND_S}s ceiling"
                ));
            }
            if task_owner_of(edge).is_some() && bound <= self.task_bound_s {
                return Err(format!(
                    "the {edge} bound {bound}s must exceed SPIRA_TRANSITIONS_TASK_BOUND {}s",
                    self.task_bound_s
                ));
            }
        }
        Ok(())
    }

    /// How far back the audit log must be read to judge every bound: the longest, and ten
    /// minutes more. An exit not seen inside it is known to be older than the horizon, which is
    /// all a bound needs.
    pub fn window_s(&self) -> u64 {
        EDGES
            .iter()
            .filter(|e| **e != ASK_EDGE)
            .filter_map(|e| self.bound(e))
            .max()
            .unwrap_or(0)
            + 600
    }

    /// The wait `edge` tolerates before it stalls; `None` for a name that is no edge. The one
    /// place an edge's bound is read, for the page, the audit window and the carry.
    pub fn bound(&self, edge: &str) -> Option<u64> {
        match edge {
            "WORKING→SUBMITTED" => Some(self.submit_bound_s),
            CUT_EDGE => Some(self.cut_bound_s),
            PR_EDGE => Some(self.pr_bound_s),
            DELIVERY_EDGE => Some(self.deliver_bound_s),
            "LANDED→ACTIVATED" => Some(self.activate_bound_s),
            ASK_EDGE => Some(self.ask_bound_s),
            _ => None,
        }
    }

    pub fn period_ms(&self) -> u64 {
        self.period_s * 1000
    }
}

/// One record waiting in a state, as `spira-lc dwell` answers it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bead {
    pub id: String,
    pub repo: String,
    pub state: String,
    pub since: u64,
    #[serde(default)]
    pub ask_held: bool,
    #[serde(default)]
    pub ask_since: Option<u64>,
    /// Why the store cannot date this bead's ask; such a bead is in no ASK age and no stall.
    #[serde(default)]
    pub cannot_tell: Option<String>,
    /// Any hold on the record: a held bead is not waiting for a cut.
    #[serde(default)]
    pub held: bool,
    /// The tip the record names; the host tests it against the landing ref.
    #[serde(default)]
    pub tip: Option<String>,
    /// The tip is already an ancestor of the landing ref: the bead is landed, not waiting.
    #[serde(default)]
    pub landed: bool,
    /// What the gate worker is doing with a SUBMITTED bead; the host reads it from the gate queue.
    #[serde(default)]
    pub gate: Option<Gating>,
    /// The live unlanded prerequisite of this SUBMITTED or CERTIFIED bead: it waits on that, not on a gate or a cut.
    #[serde(default)]
    pub waits_on: Option<String>,
    /// The first pass on which nothing explained this bead's wait, after a pass on which something did.
    #[serde(default)]
    pub wait_from: Option<u64>,
    /// Set on a SUBMITTED bead of a pr-mode repo: its pull request is what it waits on, not a gate or a cut.
    #[serde(default)]
    pub pr: Option<PrWait>,
}

/// A pr-mode SUBMITTED or CERTIFIED bead's pull request as the landing pass last read it, or the
/// open pull request of another branch it waits behind.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrWait {
    pub read: Option<PrRead>,
    #[serde(default)]
    pub behind: Option<Waits>,
}

/// A SUBMITTED bead's gate, as the gate queue and the gate's admission lease show it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Gating {
    Queued,
    /// Queued, and not startable while a host round holds the host round slot.
    HeldByHostRound,
    Running {
        since: u64,
    },
    /// The landing pass declined to queue this tip again until `until`.
    BackingOff {
        until: u64,
    },
}

impl Bead {
    /// The gate has this bead in hand: queued behind full slots, running for less than `cap`
    /// seconds, or deliberately backed off by the landing pass.
    pub fn gate_live(&self, now: u64, cap: u64, slots_free: u64) -> bool {
        match self.gate {
            Some(Gating::Queued) => slots_free == 0,
            Some(Gating::HeldByHostRound) => true,
            Some(Gating::BackingOff { until }) => now < until,
            Some(Gating::Running { since }) => now.saturating_sub(since) < cap,
            None => false,
        }
    }

    fn wait_start(&self) -> u64 {
        self.since.max(self.wait_from.unwrap_or(0))
    }

    /// Whether the bead is waiting for its gate or a cut: SUBMITTED or CERTIFIED, not held, not landed.
    fn awaits_cut(&self) -> bool {
        matches!(self.state.as_str(), "SUBMITTED" | "CERTIFIED") && !self.held && !self.landed
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub readable: bool,
    /// The blind is not a store read that failed: the page names `why` without calling it the control store.
    #[serde(default)]
    pub not_store: bool,
    /// Why the snapshot could not be read; empty when it was.
    #[serde(default)]
    pub why: String,
    /// The oldest time the audit read covered: a kind with no time is older than this.
    #[serde(default)]
    pub horizon: u64,
    #[serde(default)]
    pub beads: Vec<Bead>,
    /// Gate admission slots not held; 0 when unread, so a queued job counts as live.
    #[serde(default)]
    pub gate_slots_free: u64,
    /// The gate-records read the observe gave up on: a SUBMITTED bead with no `gate` is then unplaced, not gateless.
    #[serde(default)]
    pub gate_unread: Option<String>,
    /// Per repo, why git's ancestry was not read: its waiting beads are then not known to be unlanded.
    #[serde(default)]
    pub landed_unread: BTreeMap<String, String>,
    /// Why the release repo's landings were not tested against the releases in effect: `landed_after`
    /// then says nothing, and a LANDED→ACTIVATED stall neither rises nor clears.
    #[serde(default)]
    pub landings_unread: Option<String>,
    /// Per repo, the newest `Claim`, `Submit`, `Cut` and `Delivered`, epoch seconds.
    #[serde(default)]
    pub last: BTreeMap<String, BTreeMap<String, u64>>,
    /// The newest release activation, counting the release `current` names from its publication; `None` when there is none.
    #[serde(default)]
    pub activated_at: Option<u64>,
    /// The activation whose store restart may still be under way.
    #[serde(default)]
    pub activation: Option<Activation>,
    /// A store maintenance whose hold is on.
    #[serde(default)]
    pub maintenance: Option<Maintenance>,
    /// Per repo, the oldest Delivered after `activated_at`.
    #[serde(default)]
    pub landed_after: BTreeMap<String, u64>,
    /// Per repo, rounds in flight in any phase; `None` when they could not be counted.
    #[serde(default)]
    pub open_rounds: Option<BTreeMap<String, u64>>,
    /// The `--landed-after` the release records give. Set, it marks a snapshot whose beads, horizon
    /// and last the declared dwell supplies, the observe's beads only carrying its marks.
    #[serde(default)]
    pub dwell_after: Option<u64>,
    /// Per edge, the owner that acts when the edge's bound expires.
    #[serde(default)]
    pub owners: BTreeMap<String, Owner>,
    #[serde(default)]
    pub halt: Option<Halt>,
    /// Seconds since the landing task last observed; `None` when it never has.
    #[serde(default)]
    pub landing_quiet_s: Option<u64>,
    /// Bead → its first unlanded prerequisite: the lifecycle row's `blocked_by`, under the batchers' refusals.
    #[serde(default)]
    pub blocked: BTreeMap<String, String>,
    /// Per scope, when its current WORKING spell started; the row fills it from its carry.
    #[serde(default)]
    pub working_from: BTreeMap<String, u64>,
    /// Per owner key, epoch seconds the owning task's earliest owed wake falls due; absent for a task owed none.
    #[serde(default)]
    pub owed: BTreeMap<String, u64>,
}

/// An edge owner's last sign of life, epoch seconds, and the action of its that failed, if one did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    #[serde(default)]
    pub beat: Option<u64>,
    #[serde(default)]
    pub failed: Option<String>,
}

/// The edge that the running round's progress is the heartbeat of.
pub const DELIVERY_EDGE: &str = "IN_DELIVERY→LANDED";

/// The owner a pass's progress body makes: it beats at `updated_at`, and a detail that
/// reports the pass stalled is its action failing.
pub fn round_owner(progress: &str) -> Option<Owner> {
    let v: serde_json::Value = serde_json::from_str(progress).ok()?;
    let beat = v["updated_at"].as_u64()?;
    let failed = v["detail"]
        .as_str()
        .filter(|d| d.starts_with("stalled:"))
        .map(str::to_string);
    Some(Owner {
        beat: Some(beat),
        failed,
    })
}

/// The `progress` a delivered message on a `round/<repo>/<batch>` topic carries.
fn round_progress(delivery: &str) -> Option<serde_json::Value> {
    let message: serde_json::Value =
        serde_json::from_str(delivery.strip_prefix(TOPIC_PREFIX)?).ok()?;
    message["topic"]
        .as_str()?
        .strip_prefix("round/")?
        .split_once('/')?;
    let mut payload: serde_json::Value = serde_json::from_str(message["payload"].as_str()?).ok()?;
    let progress = payload.get_mut("progress")?.take();
    progress.is_object().then_some(progress)
}

/// `owner` as the round topics among `delivered` leave it: the progress written last stands, past
/// the end of its round, until a later one is heard.
fn heard_round(owner: Option<Owner>, delivered: &[String]) -> Option<Owner> {
    delivered
        .iter()
        .filter_map(|d| round_progress(d))
        .filter_map(|progress| round_owner(&progress.to_string()))
        .fold(owner, |held, new| match held {
            Some(held) if held.beat > new.beat => Some(held),
            _ => Some(new),
        })
}

/// The longest an edge may wait before it pages: two hours.
pub const MAX_BOUND_S: u64 = 7_200;

/// The runtime task whose pulse (`spira_config::ticked`) is the heartbeat of an edge's owner, and
/// the action it takes when the bound expires: the hold sweep raises or resurfaces the
/// ask, the dead-holder reclaim takes back a silent dwarf's bead, the batcher activates what it lands.
pub const TASK_OWNERS: [(&str, &str); 4] = [
    ("ASK→ANSWERED", HOLD_SWEEP),
    ("WORKING→SUBMITTED", DEAD_HOLDER_RECLAIM),
    ("SUBMITTED→IN_DELIVERY", BATCHER_LOCAL),
    ("LANDED→ACTIVATED", BATCHER_LOCAL),
];

pub fn task_owner_of(edge: &str) -> Option<&'static str> {
    TASK_OWNERS
        .iter()
        .find(|(e, _)| *e == edge)
        .map(|(_, t)| *t)
}

/// The owner a task's pulse makes: it beat `quiet_s` seconds before `now`, `quiet_s` being how far
/// past due its owed wake is (0 when it owes none); a task not in the status has not beaten.
pub fn task_owner(quiet_s: Option<u64>, now: u64) -> Owner {
    Owner {
        beat: quiet_s.map(|q| now.saturating_sub(q)),
        failed: None,
    }
}

/// The edge a repo's batcher pass owns: a cut is the batcher's to make, repo by repo.
pub const CUT_EDGE: &str = "SUBMITTED→IN_DELIVERY";

pub fn cut_owner_key(repo: &str) -> String {
    format!("{CUT_EDGE} {repo}")
}

/// The owner a repo's cut has: the batcher task's `beat`, and a standing `pause` in its
/// rounds-pace directory is its action failing.
pub fn pace_owner(beat: Option<u64>, pause: Option<&str>) -> Owner {
    Owner {
        beat,
        failed: pause.map(|p| format!("paused: {}", p.trim())),
    }
}

/// Whether the owner of `edge` in `scope` (its own record first, else the edge's) beat inside
/// the bound and has no failed action: an edge with no owner record is unowned, so never acting.
fn owner_acting(snap: &Snapshot, edge: &str, scope: &str, now: u64, cfg: &Config) -> bool {
    let window = if task_owner_of(edge).is_some() {
        cfg.task_bound_s
    } else {
        cfg.heartbeat_bound_s
    };
    let beating =
        |o: &Owner| o.failed.is_none() && o.beat.is_some_and(|b| now.saturating_sub(b) < window);
    if scope == ALL && edge == CUT_EDGE {
        let waiting: BTreeSet<&str> = snap
            .beads
            .iter()
            .filter(|b| b.pr.is_none() && matches!(b.state.as_str(), "SUBMITTED" | "CERTIFIED"))
            .map(|b| b.repo.as_str())
            .collect();
        return !waiting.is_empty()
            && waiting.iter().all(|r| {
                snap.owners
                    .get(&cut_owner_key(r))
                    .or_else(|| snap.owners.get(edge))
                    .is_some_and(beating)
            });
    }
    snap.owners
        .get(&format!("{edge} {scope}"))
        .or_else(|| snap.owners.get(edge))
        .is_some_and(beating)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// The `<edge> <scope>` stalls standing and not yet drained.
    pub stalled: BTreeSet<String>,
    /// The repo of each bead seen IN_DELIVERY last period.
    #[serde(default)]
    pub in_delivery: BTreeMap<String, String>,
    /// Per repo, when a bead was last seen to leave delivery for good.
    #[serde(default)]
    pub delivered: BTreeMap<String, u64>,
    /// Per SUBMITTED or CERTIFIED bead: `None` while something explains its wait, else the time its
    /// wait counts from (0: from when it entered its state).
    #[serde(default)]
    pub unexplained: BTreeMap<String, Option<u64>>,
    /// Per scope holding WORKING work, when its current unbroken spell of it started.
    #[serde(default)]
    pub working_from: BTreeMap<String, u64>,
    /// What holds the stall edges while the work plane is halted; empty when it is not.
    pub halted: String,
    /// The last time a halt was seen: no edge's wait counts from before it.
    pub resumed_at: u64,
    /// The window and `--landed-after` the next dwell is asked with; the observe's answer sets them.
    pub dwell_window: u64,
    pub dwell_after: u64,
    /// The conditions standing, in line order, and what is held on the broker for them.
    pub conditions: Vec<Standing>,
    pub published: Published,
    /// The digest of what the last log line written tabled; empty when the next one is due anyway.
    pub logged: String,
    /// Per repo, the newest time seen of each last event.
    pub events: BTreeMap<String, BTreeMap<String, u64>>,
    /// The running round as its owner, from the progress last heard on `round/`.
    pub round: Option<Owner>,
    /// When the first observe that could not finish, with none answering since, was judged; epoch milliseconds.
    pub unfinished_since: Option<u64>,
}

/// When the current run's observe may first be said not to finish.
fn grace_end(carry: &Carry, cfg: &Config) -> Option<u64> {
    carry
        .unfinished_since
        .map(|since| since.saturating_add(cfg.grace_s.saturating_mul(1000)))
}

/// One state's waiting work: count and ages, seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StateRow {
    pub count: usize,
    pub oldest: u64,
    pub p50: u64,
    pub p90: u64,
}

/// The nearest-rank `pct` percentile of sorted `ages`.
fn rank(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let i = (pct * sorted.len()).div_ceil(100).clamp(1, sorted.len()) - 1;
    sorted[i]
}

pub fn row_of(mut ages: Vec<u64>) -> StateRow {
    ages.sort_unstable();
    StateRow {
        count: ages.len(),
        oldest: ages.last().copied().unwrap_or(0),
        p50: rank(&ages, 50),
        p90: rank(&ages, 90),
    }
}

/// The beads in `scope` under table row `name`, each with the time its age counts from.
fn members<'a>(
    snap: &'a Snapshot,
    scope: &'a str,
    name: &'a str,
) -> impl Iterator<Item = (&'a Bead, u64)> {
    snap.beads
        .iter()
        .filter(move |b| scope == ALL || b.repo == scope)
        .filter_map(move |b| {
            if name == "ASK" {
                return b.ask_since.filter(|_| b.ask_held).map(|t| (b, t));
            }
            let waiting =
                b.state == name && (!matches!(name, "SUBMITTED" | "CERTIFIED") || b.awaits_cut());
            waiting.then_some((b, b.since))
        })
}

/// The ages of the beads in `scope` under table row `name`, as of `now`.
fn ages(snap: &Snapshot, scope: &str, name: &str, now: u64) -> Vec<u64> {
    members(snap, scope, name)
        .map(|(_, t)| now.saturating_sub(t))
        .collect()
}

pub fn table(snap: &Snapshot, scope: &str, now: u64) -> BTreeMap<&'static str, StateRow> {
    ROWS.iter()
        .map(|n| (*n, row_of(ages(snap, scope, n, now))))
        .collect()
}

/// `45s`, `12m`, `3h05m`, `2d04h`.
pub fn dur(s: u64) -> String {
    match s {
        0..60 => format!("{s}s"),
        60..3_600 => format!("{}m", s / 60),
        3_600..86_400 => format!("{}h{:02}m", s / 3_600, s % 3_600 / 60),
        _ => format!("{}d{:02}h", s / 86_400, s % 86_400 / 3_600),
    }
}

/// When the newest `kind` in `scope` happened, or `None` when none is inside the horizon.
fn newest(snap: &Snapshot, scope: &str, kind: &str) -> Option<u64> {
    if scope == ALL {
        snap.last
            .values()
            .filter_map(|k| k.get(kind))
            .max()
            .copied()
    } else {
        snap.last.get(scope).and_then(|k| k.get(kind)).copied()
    }
}

/// Seconds since the newest `kind` in `scope`.
fn since_last(snap: &Snapshot, scope: &str, kind: &str, now: u64) -> Option<u64> {
    newest(snap, scope, kind).map(|t| now.saturating_sub(t))
}

fn oldest_working_since(snap: &Snapshot, scope: &str) -> Option<u64> {
    members(snap, scope, "WORKING")
        .map(|(_, since)| since)
        .min()
}

/// How long `scope` has held WORKING work with no Submit.
fn working_wait(snap: &Snapshot, scope: &str, now: u64) -> u64 {
    let spell = snap
        .working_from
        .get(scope)
        .copied()
        .or_else(|| oldest_working_since(snap, scope));
    spell.map_or(0, |start| {
        now.saturating_sub(start.max(newest(snap, scope, "Submit").unwrap_or(0)))
    })
}

/// `3h05m`, or `>6h00m` when nothing was seen back to the horizon.
fn ago(age: Option<u64>, snap: &Snapshot, now: u64) -> String {
    match age {
        Some(a) => dur(a),
        None => format!(">{}", dur(now.saturating_sub(snap.horizon))),
    }
}

/// Whether nothing of `kind` happened in `scope` for `bound` seconds: a time not seen counts
/// as at least the horizon's age.
fn quiet(snap: &Snapshot, scope: &str, kind: &str, now: u64, bound: u64) -> bool {
    since_last(snap, scope, kind, now).unwrap_or(now.saturating_sub(snap.horizon)) >= bound
}

fn scopes(snap: &Snapshot) -> Vec<String> {
    let mut s: BTreeSet<String> = snap.beads.iter().map(|b| b.repo.clone()).collect();
    s.extend(snap.last.keys().cloned());
    std::iter::once(ALL.to_string()).chain(s).collect()
}

pub fn row_text(name: &str, r: &StateRow) -> String {
    if r.count == 0 {
        return format!("{name} 0");
    }
    format!(
        "{name} {} oldest {} p50 {} p90 {}",
        r.count,
        dur(r.oldest),
        dur(r.p50),
        dur(r.p90)
    )
}

/// What each bead the store cannot date an ask for says, in id order.
pub fn undated(snap: &Snapshot) -> BTreeMap<&str, &str> {
    snap.beads
        .iter()
        .filter_map(|b| Some((b.id.as_str(), b.cannot_tell.as_deref()?)))
        .collect()
}

/// The period's one table line.
pub fn table_line(snap: &Snapshot, now: u64, cfg: &Config) -> String {
    let t = table(snap, ALL, now);
    let states: Vec<String> = ROWS.iter().map(|n| row_text(n, &t[n])).collect();
    let mut repos = vec![];
    for repo in scopes(snap).into_iter().filter(|s| s != ALL) {
        let mut parts: Vec<String> = ["Claim", "Submit", "Cut", "Delivered"]
            .iter()
            .map(|k| {
                format!(
                    "{} {}",
                    k.to_lowercase(),
                    ago(since_last(snap, &repo, k, now), snap, now)
                )
            })
            .collect();
        if repo == cfg.release_repo {
            parts.push(format!(
                "activated {}",
                snap.activated_at
                    .map_or("never".into(), |a| dur(now.saturating_sub(a)))
            ));
        }
        repos.push(format!("{repo}: {}", parts.join(" ")));
    }
    format!(
        "WAIT {} || since last — {}{}",
        states.join(" | "),
        if repos.is_empty() {
            "no repo has work or events".into()
        } else {
            repos.join("; ")
        },
        dependency_clause(snap, ALL)
            .into_iter()
            .chain(pr_wait_clause(snap))
            .chain(host_hold_clause(snap, Some(now)))
            .chain(gate_unread_clause(snap))
            .chain(landed_unread_clauses(snap))
            .chain(undated(snap).values().map(|t| format!("BLIND ASK: {t}")))
            .map(|c| format!(" | {c}"))
            .collect::<String>()
    )
}

/// `waits behind PR #N: sp-a sp-b` per open pull request some bead of the landing task waits behind.
fn pr_wait_clause(snap: &Snapshot) -> Option<String> {
    let mut by_pr: BTreeMap<u64, Vec<&str>> = BTreeMap::new();
    for b in snap.beads.iter().filter(|b| b.awaits_cut()) {
        if let Some(w) = b.pr.as_ref().and_then(|p| p.behind.as_ref()) {
            by_pr.entry(w.number).or_default().push(&b.id);
        }
    }
    (!by_pr.is_empty()).then(|| {
        by_pr
            .iter()
            .map(|(n, ids)| format!("waits behind PR #{n}: {}", ids.join(" ")))
            .collect::<Vec<_>>()
            .join("; ")
    })
}

/// `gate held behind host round: sp-a 3h05m sp-b 12m` while a host round holds back queued gate
/// jobs; each item carries its time in SUBMITTED when `now` is given.
fn host_hold_clause(snap: &Snapshot, now: Option<u64>) -> Option<String> {
    let mut held: Vec<&Bead> = snap
        .beads
        .iter()
        .filter(|b| b.state == "SUBMITTED" && b.gate == Some(Gating::HeldByHostRound))
        .collect();
    held.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    let items: Vec<String> = held
        .iter()
        .map(|b| match now {
            Some(now) => format!("{} {}", b.id, dur(now.saturating_sub(b.since))),
            None => b.id.clone(),
        })
        .collect();
    (!items.is_empty()).then(|| format!("gate held behind host round: {}", items.join(" ")))
}

/// The read that did not finish and the SUBMITTED beads it left unplaced.
fn gate_unread(snap: &Snapshot) -> Option<(&str, Vec<&str>)> {
    let read = snap.gate_unread.as_deref()?;
    let mut ids: Vec<&str> = snap
        .beads
        .iter()
        .filter(|b| b.state == "SUBMITTED" && b.pr.is_none() && b.gate.is_none())
        .map(|b| b.id.as_str())
        .collect();
    ids.sort_unstable();
    (!ids.is_empty()).then_some((read, ids))
}

fn gate_unread_clause(snap: &Snapshot) -> Option<String> {
    gate_unread(snap).map(|(read, ids)| {
        format!(
            "gate placement not read ({read} had not answered): {}",
            ids.join(" ")
        )
    })
}

/// One clause per repo whose ancestry was not read, naming the beads it left waiting.
fn landed_unread_clauses(snap: &Snapshot) -> Vec<String> {
    let beads = snap.landed_unread.iter().map(|(repo, why)| {
        let mut ids: Vec<&str> = snap
            .beads
            .iter()
            .filter(|b| matches!(b.state.as_str(), "SUBMITTED" | "CERTIFIED"))
            .filter(|b| b.repo == *repo)
            .map(|b| b.id.as_str())
            .collect();
        ids.sort_unstable();
        format!("landed ancestry not read ({why}): {}", ids.join(" "))
    });
    let landings = snap
        .landings_unread
        .iter()
        .map(|why| format!("release landings not read ({why})"));
    beads.chain(landings).collect()
}

/// The newest of each event in `before` or `snap`. An event cannot unhappen, so one `snap` lacks
/// has only left the dwell window.
pub fn newest_events(
    before: &BTreeMap<String, BTreeMap<String, u64>>,
    snap: &Snapshot,
) -> BTreeMap<String, BTreeMap<String, u64>> {
    let mut out = before.clone();
    for (repo, kinds) in &snap.last {
        for (kind, at) in kinds {
            let slot = out
                .entry(repo.clone())
                .or_default()
                .entry(kind.clone())
                .or_insert(*at);
            *slot = (*slot).max(*at);
        }
    }
    out
}

/// What a table line tables, with no age in it: a line is due when this differs.
fn table_facts(
    snap: &Snapshot,
    events: &BTreeMap<String, BTreeMap<String, u64>>,
    over: &[&str],
    stalls: &BTreeSet<String>,
) -> String {
    let rows: Vec<BTreeSet<&str>> = ROWS
        .iter()
        .map(|n| members(snap, ALL, n).map(|(b, _)| b.id.as_str()).collect())
        .collect();
    serde_json::json!([
        rows,
        events,
        snap.activated_at,
        dependency_clause(snap, ALL),
        pr_wait_clause(snap),
        host_hold_clause(snap, None),
        gate_unread_clause(snap),
        landed_unread_clauses(snap),
        undated(snap),
        over,
        stalls
    ])
    .to_string()
}

/// One stalled edge in one scope, with its evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stall {
    pub edge: &'static str,
    pub scope: String,
    pub evidence: String,
}

impl Stall {
    pub fn key(&self) -> String {
        format!("{} {}", self.edge, self.scope)
    }
}

fn last_at(snap: &Snapshot, scope: &str, kind: &str) -> String {
    newest(snap, scope, kind)
        .map_or_else(|| format!("none since {}", iso8601(snap.horizon)), iso8601)
}

fn dependency_clause(snap: &Snapshot, scope: &str) -> Option<String> {
    let waits: Vec<(String, String, String)> = snap
        .beads
        .iter()
        .filter(|b| scope == ALL || b.repo == scope)
        .filter_map(|b| {
            let dep = b.waits_on.as_ref()?;
            let state = snap
                .beads
                .iter()
                .find(|d| d.id == *dep)
                .map_or_else(String::new, |d| d.state.clone());
            Some((b.id.clone(), dep.clone(), state))
        })
        .collect();
    dependency::clause(&waits)
}

/// `waited` says which exit has not happened, and for how long.
fn evidence(
    snap: &Snapshot,
    scope: &str,
    now: u64,
    held: &[&str],
    waited: &str,
    bound: u64,
) -> String {
    let t = table(snap, scope, now);
    let held: Vec<String> = held.iter().map(|n| row_text(n, &t[n])).collect();
    let lasts: Vec<String> = ["Claim", "Submit", "Cut", "Delivered"]
        .iter()
        .map(|k| format!("{k} {}", last_at(snap, scope, k)))
        .collect();
    format!(
        "{}; {waited} (bound {}); last: {}",
        held.join(", "),
        dur(bound),
        lasts.join(", ")
    )
}

fn cut_evidence(snap: &Snapshot, scope: &str, now: u64, cfg: &Config, bound: u64) -> String {
    let t = table(snap, scope, now);
    let held: Vec<String> = ["SUBMITTED", "CERTIFIED"]
        .iter()
        .map(|n| row_text(n, &t[n]))
        .collect();
    let lasts: Vec<String> = ["Claim", "Submit", "Cut", "Delivered"]
        .iter()
        .map(|k| format!("{k} {}", last_at(snap, scope, k)))
        .collect();
    let deps = dependency_clause(snap, scope).map_or(String::new(), |c| format!("; {c}"));
    format!(
        "{}{deps}; oldest uncovered waited {} (bound {}); no Delivered for {}; last: {}",
        held.join(", "),
        dur(uncovered_wait(snap, scope, now, cfg)),
        dur(bound),
        ago(since_last(snap, scope, "Delivered", now), snap, now),
        lasts.join(", ")
    )
}

/// The repo of a bead whose lifecycle record names none.
pub const UNATTRIBUTED: &str = "-";

/// Whether `repo` has no free round slot: as many rounds open as the limit allows. A bead with
/// no recorded repo waits behind any repo's full set of rounds, as it cannot be told apart.
fn round_slots_full(snap: &Snapshot, repo: &str, cfg: &Config) -> bool {
    let full = |n: &u64| *n > 0 && *n >= cfg.round_max_open;
    snap.open_rounds.as_ref().is_some_and(|open| {
        if repo == UNATTRIBUTED {
            open.values().any(full)
        } else {
            open.get(repo).is_some_and(full)
        }
    })
}

/// The oldest wait for a cut in `scope` among repos with a free round slot; the `*` scope counts
/// only the repos a full set of open rounds does not already cover.
fn uncovered_wait(snap: &Snapshot, scope: &str, now: u64, cfg: &Config) -> u64 {
    snap.beads
        .iter()
        .filter(|b| uncovered(snap, b, scope, now, cfg))
        .map(|b| now.saturating_sub(b.wait_start()))
        .max()
        .unwrap_or(0)
}

fn uncovered(snap: &Snapshot, b: &Bead, scope: &str, now: u64, cfg: &Config) -> bool {
    (scope == ALL || b.repo == scope)
        && b.awaits_cut()
        && b.pr.is_none()
        && b.waits_on.is_none()
        && !round_slots_full(snap, &b.repo, cfg)
        && !(b.state == "SUBMITTED" && b.gate_live(now, cfg.gate_timeout_s, snap.gate_slots_free))
}

/// The oldest uncovered bead in `scope`, and what holds it back.
fn oldest_uncovered(snap: &Snapshot, scope: &str, now: u64, cfg: &Config) -> String {
    let Some(b) = snap
        .beads
        .iter()
        .filter(|b| uncovered(snap, b, scope, now, cfg))
        .min_by_key(|b| b.wait_start())
    else {
        return String::new();
    };
    let state_of = |id: &str| {
        snap.beads
            .iter()
            .find(|d| d.id == id)
            .map(|d| dependency::prerequisite_state(&d.state, d.held))
    };
    let idle = dependency::blocker_of(&b.id, &snap.blocked, &state_of).filter(|(_, state)| {
        !state
            .as_deref()
            .is_some_and(|s| dependency::LIVE.contains(&s))
    });
    let blocked = idle.map(|(dep, state)| dependency::blocked_by_text(&dep, state.as_deref()));
    let gate = match (b.state.as_str(), &b.gate) {
        ("SUBMITTED", None) if snap.gate_unread.is_some() => {
            Some("gate placement not read".to_string())
        }
        ("CERTIFIED", _) | (_, None) => None,
        (_, Some(Gating::Running { since })) => Some(format!(
            "gate running {}, past SPIRA_GATE_TIMEOUT {}",
            dur(now.saturating_sub(*since)),
            dur(cfg.gate_timeout_s)
        )),
        (_, Some(Gating::Queued | Gating::HeldByHostRound)) => {
            Some("queued, a gate slot free".to_string())
        }
        (_, Some(Gating::BackingOff { until })) => {
            Some(format!("gate backed off until {}", iso8601(*until)))
        }
    };
    let why = match (gate, blocked) {
        (Some(gate), Some(blocked)) => format!("{gate}; {blocked}"),
        (Some(only), None) | (None, Some(only)) => only,
        (None, None) if b.state == "CERTIFIED" => "certified, not cut".to_string(),
        (None, None) => "no gate queued or running".to_string(),
    };
    format!(
        "; oldest uncovered: {} {} {} ({why})",
        b.id,
        b.state,
        dur(now.saturating_sub(b.wait_start()))
    )
}

/// The pr-mode beads in `scope` whose pull request has waited out its bound, as evidence: running
/// checks are not waiting while the landing task is observing, red ones are due once the bound has passed or the landing task is not observing.
fn pr_waits(snap: &Snapshot, scope: &str, now: u64, cfg: &Config) -> Vec<String> {
    let landing_observing = snap.landing_quiet_s.is_some_and(|q| q < cfg.task_bound_s);
    snap.beads
        .iter()
        .filter(|b| (scope == ALL || b.repo == scope) && b.awaits_cut())
        .filter_map(|b| {
            let wait = b.pr.as_ref()?;
            let (what, age) = match (&wait.read, &wait.behind) {
                (Some(r), _) => (
                    format!("PR #{} {}", r.number, pr_status_word(r.status)),
                    now.saturating_sub(r.since),
                ),
                (None, Some(w)) => (
                    format!("waits behind PR #{} ({})", w.number, w.br),
                    now.saturating_sub(b.since),
                ),
                (None, None) => ("no pull request".to_string(), now.saturating_sub(b.since)),
            };
            let head_live = wait.behind.as_ref().is_some_and(|w| {
                snap.beads.iter().any(|h| {
                    Some(h.id.as_str()) == w.br.strip_prefix("spira/") && !h.held && !h.landed
                })
            });
            let due = match wait.read.map(|r| r.status) {
                Some(PrStatus::Red) => !landing_observing || age >= cfg.pr_bound_s,
                Some(PrStatus::Running) if landing_observing => false,
                None if head_live && landing_observing => false,
                _ => age >= cfg.pr_bound_s,
            };
            due.then(|| {
                format!(
                    "{}: {what} for {} (bound {})",
                    b.id,
                    dur(age),
                    dur(cfg.pr_bound_s)
                )
            })
        })
        .collect()
}

fn pr_status_word(s: PrStatus) -> &'static str {
    match s {
        PrStatus::Unread => "unread",
        PrStatus::Running => "running",
        PrStatus::Green => "green",
        PrStatus::Red => "red",
        PrStatus::Merged => "merged",
    }
}

/// Every edge stalled in every scope of `snap`. The `*` scope stands only for an edge no single
/// repo is stalled on: work spread thinly across repos that, together, has stopped moving.
pub fn stalls(snap: &Snapshot, now: u64, cfg: &Config) -> Vec<Stall> {
    let mut out = vec![];
    for scope in scopes(snap) {
        let t = table(snap, &scope, now);
        for edge in EDGES {
            let bound = cfg.bound(edge).unwrap_or(0);
            let found = match edge {
                "WORKING→SUBMITTED" => {
                    let wait = working_wait(snap, &scope, now);
                    (t["WORKING"].count as u64 >= cfg.working_min.max(1) && wait >= bound).then(|| evidence(snap, &scope, now, &["WORKING"], &format!("no Submit while WORKING for {}", dur(wait)), bound))
                }
                CUT_EDGE => {
                    (quiet(snap, &scope, "Delivered", now, bound) && uncovered_wait(snap, &scope, now, cfg) >= bound).then(|| cut_evidence(snap, &scope, now, cfg, bound) + &oldest_uncovered(snap, &scope, now, cfg))
                }
                PR_EDGE => Some(pr_waits(snap, &scope, now, cfg)).filter(|w| !w.is_empty()).map(|w| format!("{} submitted pull request(s) not landed: {}", w.len(), w.join(", "))),
                DELIVERY_EDGE => (t["IN_DELIVERY"].oldest >= bound && quiet(snap, &scope, "Delivered", now, bound)).then(|| evidence(snap, &scope, now, &["IN_DELIVERY"], &format!("no Delivered for {}", ago(since_last(snap, &scope, "Delivered", now), snap, now)), bound)),
                "LANDED→ACTIVATED" if scope == cfg.release_repo && cfg.ships_release => snap.landed_after.get(&scope).copied().filter(|l| now.saturating_sub(*l) >= bound).map(|landed| {
                    let act = snap.activated_at.map_or("never".into(), iso8601);
                    format!("oldest landing not yet active {} ago at {} (bound {}); last activation {act}; last Delivered {}", dur(now.saturating_sub(landed)), iso8601(landed), dur(bound), last_at(snap, &scope, "Delivered"))
                }),
                ASK_EDGE => {
                    let ask = t["ASK"];
                    (ask.count > 0 && ask.oldest >= bound).then(|| {
                        let over = ages(snap, &scope, "ASK", now).into_iter().filter(|a| *a >= bound).count();
                        let ids: Vec<&str> = snap.beads.iter().filter(|b| b.ask_held && (scope == ALL || b.repo == scope) && b.ask_since.is_some_and(|t| now.saturating_sub(t) >= bound)).map(|b| b.id.as_str()).collect();
                        format!("{}; {over} held past {} unanswered: {}", row_text("ASK", &ask), dur(bound), ids.join(" "))
                    })
                }
                _ => None,
            };
            if let Some(evidence) = found.filter(|_| !owner_acting(snap, edge, &scope, now, cfg)) {
                out.push(Stall {
                    edge,
                    scope: scope.clone(),
                    evidence,
                });
            }
        }
    }
    let by_repo: BTreeSet<&str> = out
        .iter()
        .filter(|s| s.scope != ALL)
        .map(|s| s.edge)
        .collect();
    out.retain(|s| s.scope != ALL || !by_repo.contains(s.edge));
    out
}

/// The latest of `times`, or none while any of them is unknown: a condition that needs every one holds only after all.
fn all_by(times: &[Option<u64>]) -> Option<u64> {
    times
        .iter()
        .copied()
        .collect::<Option<Vec<u64>>>()?
        .into_iter()
        .max()
}

/// `snap` as `judge` judged it: each bead's unexplained wait, each scope's WORKING spell and the delivered times, as `next` carries them.
fn amended(snap: &Snapshot, next: &Carry) -> Snapshot {
    let mut out = with_delivered(snap, &next.delivered);
    for b in out
        .beads
        .iter_mut()
        .filter(|b| matches!(b.state.as_str(), "SUBMITTED" | "CERTIFIED"))
    {
        b.wait_from = next
            .unexplained
            .get(&b.id)
            .copied()
            .flatten()
            .filter(|from| *from > 0);
    }
    out.working_from = next.working_from.clone();
    out
}

/// The first moment after `now_ms` at which a bound the snapshot is waiting on lapses: an edge's wait, an owner's silence, the halt grace, a gate's cap, an activation window.
pub fn due(next: &Carry, snap: &Snapshot, now_ms: u64, cfg: &Config) -> Option<u64> {
    let now = now_ms / 1000;
    if snap.halt.is_some() {
        return None;
    }
    if !snap.readable {
        return snap
            .activation
            .as_ref()
            .filter(|_| snap.maintenance.is_none())
            .map(|a| (a.since + cfg.activation_bound_s + 1) * 1000)
            .filter(|at| *at > now_ms);
    }
    let snap = &amended(snap, next);
    let mut at: Vec<u64> = vec![];
    let delivered = |scope: &str| newest(snap, scope, "Delivered").unwrap_or(snap.horizon);
    for scope in scopes(snap) {
        let scope = scope.as_str();
        let oldest = |name: &str| members(snap, scope, name).map(|(_, t)| t).min();
        let working = (table(snap, scope, now)["WORKING"].count as u64 >= cfg.working_min.max(1))
            .then(|| {
                snap.working_from
                    .get(scope)
                    .copied()
                    .or_else(|| oldest_working_since(snap, scope))
            })
            .flatten();
        at.extend(working.map(|spell| {
            spell.max(newest(snap, scope, "Submit").unwrap_or(0)) + cfg.submit_bound_s
        }));
        let uncovered_from = snap
            .beads
            .iter()
            .filter(|b| uncovered(snap, b, scope, now, cfg))
            .map(Bead::wait_start)
            .min();
        at.extend(all_by(&[uncovered_from, Some(delivered(scope))]).map(|t| t + cfg.cut_bound_s));
        at.extend(
            oldest("IN_DELIVERY")
                .and_then(|since| all_by(&[Some(since), Some(delivered(scope))]))
                .map(|t| t + cfg.deliver_bound_s),
        );
        at.extend(
            snap.beads
                .iter()
                .filter(|b| (scope == ALL || b.repo == scope) && b.awaits_cut())
                .filter_map(|b| {
                    Some(b.pr.as_ref()?.read.map_or(b.since, |r| r.since) + cfg.pr_bound_s)
                }),
        );
        at.extend(
            snap.landed_after
                .get(scope)
                .filter(|_| cfg.ships_release || scope != cfg.release_repo)
                .map(|landed| landed + cfg.activate_bound_s),
        );
        at.extend(oldest("ASK").map(|since| since + cfg.ask_bound_s));
    }
    for b in snap.beads.iter().filter(|b| b.state == "SUBMITTED") {
        at.extend(match b.gate {
            Some(Gating::Running { since }) => Some(since + cfg.gate_timeout_s),
            Some(Gating::BackingOff { until }) => Some(until),
            _ => None,
        });
    }
    for (key, owner) in snap.owners.iter().filter(|(_, o)| o.failed.is_none()) {
        let edge = key.split(' ').next().unwrap_or_default();
        at.extend(
            match (
                task_owner_of(edge),
                snap.owed.get(key).or_else(|| snap.owed.get(edge)),
            ) {
                (Some(_), owed) => owed.map(|owed| owed + cfg.task_bound_s),
                (None, _) => owner.beat.map(|beat| beat + cfg.heartbeat_bound_s),
            },
        );
    }
    if next.resumed_at > 0 {
        at.extend(
            stalls(snap, now, cfg)
                .iter()
                .filter_map(|s| cfg.bound(s.edge))
                .map(|bound| next.resumed_at + bound),
        );
    }
    at.into_iter()
        .map(|t| t * 1000)
        .filter(|t| *t > now_ms)
        .min()
}

/// The snapshot a `spira-lc dwell` answer and the newest activation make. The store's
/// `Deliver` is a round cut taking the bead, so it is tabled as `Cut`.
pub fn snapshot_of(
    dwell: &serde_json::Value,
    activated_at: Option<u64>,
    landed_after: BTreeMap<String, u64>,
) -> Result<Snapshot, String> {
    let n = |v: &serde_json::Value| v.as_i64().map(|t| t.max(0) as u64);
    let beads: Vec<Bead> = dwell["beads"]
        .as_array()
        .ok_or("dwell answered no beads list")?
        .iter()
        .map(|b| serde_json::from_value(b.clone()).map_err(|e| format!("dwell bead unparsed: {e}")))
        .collect::<Result<_, _>>()?;
    let horizon = n(&dwell["horizon"]).ok_or("dwell answered no horizon")?;
    let mut last = BTreeMap::new();
    for (repo, kinds) in dwell["last"]
        .as_object()
        .ok_or("dwell answered no last map")?
    {
        let mut by: BTreeMap<String, u64> = BTreeMap::new();
        for (k, t) in kinds.as_object().into_iter().flatten() {
            let name = if k == "Deliver" { "Cut" } else { k.as_str() };
            if let Some(t) = n(t) {
                by.insert(name.to_string(), t);
            }
        }
        last.insert(repo.clone(), by);
    }
    Ok(Snapshot {
        readable: true,
        not_store: false,
        why: String::new(),
        horizon,
        beads,
        gate_slots_free: 0,
        gate_unread: None,
        landed_unread: BTreeMap::new(),
        landings_unread: None,
        last,
        activated_at,
        activation: None,
        maintenance: None,
        landed_after,
        open_rounds: None,
        dwell_after: None,
        owners: BTreeMap::new(),
        halt: None,
        landing_quiet_s: None,
        blocked: BTreeMap::new(),
        working_from: BTreeMap::new(),
        owed: BTreeMap::new(),
    })
}

/// Whether `commit` is an ancestor of `release` (`git merge-base --is-ancestor`),
/// or why it could not be asked.
pub type Ancestor<'a> = &'a dyn Fn(&str, &str) -> Result<bool, String>;

/// Marks each bead waiting for a cut whose tip `on_landing_ref(repo, tip)` says is landed. A tip
/// that cannot be tested stays waiting: the page errs toward speaking.
pub fn mark_landed(
    snap: &mut Snapshot,
    on_landing_ref: &dyn Fn(&str, &str) -> Result<bool, String>,
) {
    for b in snap
        .beads
        .iter_mut()
        .filter(|b| matches!(b.state.as_str(), "SUBMITTED" | "CERTIFIED"))
    {
        b.landed = b
            .tip
            .as_deref()
            .is_some_and(|tip| on_landing_ref(&b.repo, tip) == Ok(true));
    }
}

/// Sets `gate` on each SUBMITTED bead the gate worker has, or whose tip the landing pass has
/// backed off (`backoffs` are (tip, until)). A bead it cannot place keeps none: the page errs toward speaking.
pub fn mark_gated(
    snap: &mut Snapshot,
    gates: &BTreeMap<String, Gating>,
    backoffs: &[(String, u64)],
) {
    for b in snap.beads.iter_mut().filter(|b| b.state == "SUBMITTED") {
        b.gate = gates.get(&b.id).cloned().or_else(|| {
            let tip = b.tip.as_deref()?;
            backoffs
                .iter()
                .find(|(t, _)| t == tip)
                .map(|(_, until)| Gating::BackingOff { until: *until })
        });
    }
}

/// Marks each SUBMITTED or CERTIFIED bead whose repo `is_pr` says lands by pull request.
pub fn mark_prs(snap: &mut Snapshot, is_pr: &dyn Fn(&str) -> bool) {
    for b in snap
        .beads
        .iter_mut()
        .filter(|b| matches!(b.state.as_str(), "SUBMITTED" | "CERTIFIED") && is_pr(&b.repo))
    {
        b.pr = Some(PrWait::default());
    }
}

/// Gives each marked bead the read, and the pull request it waits behind, that the landing pass carries for it.
pub fn fill_prs(
    snap: &mut Snapshot,
    reads: &BTreeMap<String, PrRead>,
    waits: &BTreeMap<String, Waits>,
) {
    for b in snap.beads.iter_mut().filter(|b| b.pr.is_some()) {
        b.pr = Some(PrWait {
            read: reads.get(&b.id).copied(),
            behind: waits.get(&b.id).cloned(),
        });
    }
}

/// Sets `waits_on` on each SUBMITTED or CERTIFIED bead whose prerequisite in `blocked` is live.
pub fn mark_blocked(snap: &mut Snapshot, blocked: &BTreeMap<String, String>) {
    let states: BTreeMap<String, String> = snap
        .beads
        .iter()
        .map(|b| {
            (
                b.id.clone(),
                dependency::prerequisite_state(&b.state, b.held),
            )
        })
        .collect();
    let state_of = |id: &str| states.get(id).cloned();
    for b in snap
        .beads
        .iter_mut()
        .filter(|b| matches!(b.state.as_str(), "SUBMITTED" | "CERTIFIED"))
    {
        b.waits_on = dependency::live_blocker(&b.id, blocked, &state_of).map(|(dep, _)| dep);
    }
}

/// When the oldest landing in `landed` that no release in effect contains landed. Landings
/// with no commit, or with no release in effect, are judged by time; one whose ancestry
/// cannot be tested against any of them counts as unreleased, so the edge pages.
pub fn oldest_unreleased(
    landed: &[serde_json::Value],
    in_effect: &[String],
    recorded: Option<u64>,
    ancestor: Ancestor,
) -> Option<u64> {
    let mut landings: Vec<(u64, &str)> = landed
        .iter()
        .filter_map(|l| {
            Some((
                l["at"].as_i64()?.max(0) as u64,
                l["commit"].as_str().unwrap_or(""),
            ))
        })
        .collect();
    landings.sort_unstable();
    // Landings are one line of history: a release containing the newest contains the rest.
    let contained = |commit: &str| {
        in_effect
            .iter()
            .any(|release| ancestor(commit, release) == Ok(true))
    };
    if let Some((_, newest)) = landings.last() {
        if landings.len() > 1 && landings.iter().all(|(_, c)| !c.is_empty()) && contained(newest) {
            return None;
        }
    }
    for (at, commit) in landings {
        let unreleased = if in_effect.is_empty() || commit.is_empty() {
            recorded.is_none_or(|r| at > r)
        } else {
            !contained(commit)
        };
        if unreleased {
            return Some(at);
        }
    }
    None
}

fn log_line(now_ms: u64, line: &str) -> Effect {
    Effect::Request(Request {
        name: LOG_APPEND.into(),
        key: format!("{NAME}:log:{now_ms}:{:016x}", conditions::fnv1a(line)),
        input: format!("{} [watch:{TAG}] {line}", iso8601(now_ms / 1000)),
        deadline_ms: DEADLINE_MS,
    })
}

/// The digest a table line's facts are remembered by, as the carry has always held it.
fn digest(s: &str) -> String {
    format!(
        "{:016x}{:016x}",
        conditions::fnv1a(s),
        conditions::fnv1a(&format!("\u{0}{s}"))
    )
}

/// `line`, unless the last line written had the same `facts`.
fn log_on_change(carry: &mut Carry, acts: &mut Vec<Effect>, now_ms: u64, facts: &str, line: &str) {
    let key = digest(facts);
    if carry.logged != key {
        carry.logged = key;
        acts.push(log_line(now_ms, line));
    }
}

pub fn pace_owners_of(
    pace: &[(String, Option<String>)],
    beat: Option<u64>,
) -> Vec<(String, Owner)> {
    pace.iter()
        .map(|(repo, pause)| (cut_owner_key(repo), pace_owner(beat, pause.as_deref())))
        .collect()
}

/// A snapshot that is not there: the store or the release records could not be read.
pub fn blind(why: &str) -> Snapshot {
    Snapshot {
        readable: false,
        why: why.into(),
        ..Default::default()
    }
}

/// The file the observe's worker keeps current with the phase it is in: `<began ms> <phase> [<repo>]`.
pub const PHASE_MARKER: &str = "transitions.observe-phase";

/// The part of the observe a phase is, and whether it is a read of the lifecycle control store.
pub fn part_of(phase: &str, repo: &str) -> (String, bool) {
    let git = if repo.is_empty() {
        String::new()
    } else {
        format!(" on repo {repo}")
    };
    match phase {
        "scheduler" => ("the scheduler's status".into(), false),
        "blocked" => ("store read: the prerequisite list".into(), true),
        "open_rounds" => ("store read: the open-rounds list".into(), true),
        "mark_landed" => (format!("landed ancestry (git{git})"), false),
        "mark_gated" => (
            "the gate records (gate queue, admission leases, backoffs)".into(),
            false,
        ),
        "mark_gated.queue" => ("the gate queue".into(), false),
        "mark_gated.admission" => ("the gate slot leases".into(), false),
        "mark_gated.host_slot" => ("the host round slot".into(), false),
        "mark_gated.backoffs" => ("the gate back-off records".into(), false),
        "mark_gated.repo_map" => ("the repo map".into(), false),
        _ => ("the observe's own start".into(), false),
    }
}

/// `snap` with each repo's Delivered time no older than `seen`: a landing the audit read missed.
pub fn with_delivered(snap: &Snapshot, seen: &BTreeMap<String, u64>) -> Snapshot {
    let mut out = snap.clone();
    for (repo, at) in seen {
        let slot = out
            .last
            .entry(repo.clone())
            .or_default()
            .entry("Delivered".into())
            .or_insert(*at);
        *slot = (*slot).max(*at);
    }
    out
}

/// Each table row over its bound, with its oldest age and the bound: the oldest age of the row,
/// or `uncovered_wait` for SUBMITTED, against the bound of the edge leaving it. READY and
/// REWORK have no bound.
fn over_rows(snap: &Snapshot, now: u64, cfg: &Config) -> Vec<(&'static str, u64, u64)> {
    let t = table(snap, ALL, now);
    let judged = [
        ("WORKING", t["WORKING"].oldest, "WORKING→SUBMITTED"),
        ("SUBMITTED", uncovered_wait(snap, ALL, now, cfg), CUT_EDGE),
        ("IN_DELIVERY", t["IN_DELIVERY"].oldest, DELIVERY_EDGE),
        ("ASK", t["ASK"].oldest, ASK_EDGE),
    ];
    judged
        .into_iter()
        .filter_map(|(row, age, edge)| {
            Some((row, age, cfg.bound(edge)?)).filter(|(_, age, bound)| *age > 0 && age >= bound)
        })
        .collect()
}

/// The rows over their bound, scope `ALL`.
pub fn over(snap: &Snapshot, now: u64, cfg: &Config) -> BTreeSet<&'static str> {
    over_rows(snap, now, cfg)
        .into_iter()
        .map(|(row, _, _)| row)
        .collect()
}

/// A scope's topic subject: `*` is `all`.
pub fn subject(scope: &str) -> String {
    if scope == ALL {
        "all".into()
    } else {
        scope.into()
    }
}

fn blind_condition(line: String) -> Standing {
    Standing {
        id: "blind".into(),
        subject: subject(ALL),
        line,
    }
}

pub fn decide(carry: &Carry, snap: &Snapshot, now_ms: u64, cfg: &Config) -> (Carry, Vec<Effect>) {
    let (mut next, mut acts) = judge(carry, snap, now_ms, cfg);
    let (published, change) = conditions::settle(
        TAG,
        &next.published,
        conditions::lines(&next.conditions),
        now_ms,
    );
    next.published = published;
    acts.extend(change.map(Effect::Publish));
    (next, acts)
}

fn judge(carry: &Carry, snap: &Snapshot, now_ms: u64, cfg: &Config) -> (Carry, Vec<Effect>) {
    let now = now_ms / 1000;
    let mut next = carry.clone();
    let mut acts = vec![];
    if snap.not_store {
        next.unfinished_since = carry.unfinished_since.or(Some(now_ms));
    }
    if let Some(h) = &snap.halt {
        next.halted = h.held_text(now);
        next.resumed_at = now;
        return (next, acts);
    }
    next.halted.clear();
    if !snap.readable {
        let orphaned = snap.maintenance.as_ref().filter(|m| !m.owner_alive);
        conditions::drop_orphans(&mut next.conditions, orphaned.map(|m| m.since));
        if let Some(m) = &snap.maintenance {
            if m.owner_alive {
                let line = watcher_pure::activation::maintenance_wait(&m.owner, m.since, &m.why);
                log_on_change(&mut next, &mut acts, now_ms, &line, &line);
            } else {
                conditions::lead(
                    &mut next.conditions,
                    conditions::orphan(m.since, crate::watch_throughput::maintenance_orphaned(m)),
                );
            }
            return (next, acts);
        }
        if let Some(a) = &snap.activation {
            let line = watcher_pure::activation::restart_wait(a, cfg.activation_bound_s, &snap.why);
            log_on_change(&mut next, &mut acts, now_ms, &line, &line);
            return (next, acts);
        }
        let page = if snap.not_store {
            format!("P0 BLIND: the observe could not finish ({}), so no state's wait is being watched — this is not an all-clear", snap.why)
        } else {
            format!("P0 BLIND: the lifecycle control store cannot be read ({}), so no state's wait is being watched — this is not an all-clear", snap.why)
        };
        // A cut observe the next one repairs leaves no stretch of waits unwatched.
        if !snap.not_store || grace_end(&next, cfg).is_none_or(|end| now_ms >= end) {
            conditions::lead(&mut next.conditions, blind_condition(page));
        }
        let line = format!("WAIT BLIND: {}", snap.why);
        log_on_change(&mut next, &mut acts, now_ms, &line, &line);
        return (next, acts);
    }
    next.delivered = carry
        .delivered
        .iter()
        .filter(|(_, at)| **at >= snap.horizon)
        .map(|(r, at)| (r.clone(), *at))
        .collect();
    for (id, repo) in &carry.in_delivery {
        if !snap.beads.iter().any(|b| &b.id == id) {
            next.delivered.insert(repo.clone(), now);
        }
    }
    next.in_delivery = snap
        .beads
        .iter()
        .filter(|b| b.state == "IN_DELIVERY")
        .map(|b| (b.id.clone(), b.repo.clone()))
        .collect();
    let mut amended = with_delivered(snap, &next.delivered);
    next.unexplained = BTreeMap::new();
    for b in amended
        .beads
        .iter_mut()
        .filter(|b| matches!(b.state.as_str(), "SUBMITTED" | "CERTIFIED"))
    {
        let entry = if uncovered(snap, b, ALL, now, cfg) {
            match carry.unexplained.get(&b.id) {
                Some(None) => Some(now),
                Some(Some(from)) => Some(*from),
                None => Some(0),
            }
        } else {
            None
        };
        b.wait_from = entry.filter(|from| *from > 0);
        next.unexplained.insert(b.id.clone(), entry);
    }
    next.working_from = scopes(&amended)
        .into_iter()
        .filter_map(|scope| {
            let oldest = oldest_working_since(&amended, &scope)?;
            let start = carry.working_from.get(&scope).copied().unwrap_or(oldest);
            Some((scope, start))
        })
        .collect();
    amended.working_from = next.working_from.clone();
    let snap = &amended;
    let blind_asks = undated(snap);
    let rows = over_rows(snap, now, cfg);
    let over_line = |(row, age, bound): &(&str, u64, u64)| {
        format!(
            "OVER {row} {} (bound {}){}",
            dur(*age),
            dur(*bound),
            if *row == "SUBMITTED" {
                oldest_uncovered(snap, ALL, now, cfg)
            } else {
                String::new()
            }
        )
    };
    let found: Vec<Stall> = stalls(snap, now, cfg)
        .into_iter()
        .filter(|s| {
            carry.stalled.contains(&s.key())
                || cfg
                    .bound(s.edge)
                    .is_none_or(|b| now.saturating_sub(carry.resumed_at) >= b)
        })
        .collect();
    let mut keys: BTreeSet<String> = found.iter().map(Stall::key).collect();
    let activation = format!("LANDED→ACTIVATED {}", cfg.release_repo);
    let held = cfg.ships_release && snap.landings_unread.is_some() && carry.stalled.contains(&activation);
    if held {
        keys.insert(activation.clone());
    }
    next.events = newest_events(&carry.events, snap);
    let over_names: Vec<&str> = rows.iter().map(|r| r.0).collect();
    let facts = table_facts(snap, &next.events, &over_names, &keys);
    log_on_change(
        &mut next,
        &mut acts,
        now_ms,
        &facts,
        &table_line(snap, now, cfg),
    );
    let stall_line = |s: &Stall| {
        let scope = if s.scope == ALL {
            "all repos"
        } else {
            &s.scope
        };
        format!("P0 STALL {} ({scope}): {}", s.edge, s.evidence)
    };
    let repo_of = |id: &str| {
        snap.beads
            .iter()
            .find(|b| b.id == id)
            .map_or_else(String::new, |b| b.repo.clone())
    };
    let mut standing: Vec<Standing> = blind_asks
        .iter()
        .map(|(id, text)| Standing {
            id: format!("ask/{id}"),
            subject: repo_of(id),
            line: format!("P0 BLIND: {text}"),
        })
        .collect();
    standing.extend(rows.iter().map(|r| Standing {
        id: format!("over/{}", r.0),
        subject: subject(ALL),
        line: over_line(r),
    }));
    standing.extend(found.iter().map(|s| Standing {
        id: format!("stall/{}", s.key()),
        subject: subject(&s.scope),
        line: stall_line(s),
    }));
    standing.extend(gate_unread(snap).map(|(read, _)| Standing {
        id: format!("gate-unread/{read}"),
        subject: subject(ALL),
        line: format!("gate placement of SUBMITTED beads not read ({read} had not answered)"),
    }));
    if held {
        let id = format!("stall/{activation}");
        standing.extend(carry.conditions.iter().find(|c| c.id == id).cloned());
    }
    standing.extend(snap.landings_unread.iter().map(|why| Standing {
        id: "landings-unread".into(),
        subject: subject(ALL),
        line: format!("release landings not read ({why})"),
    }));
    standing.extend(snap.landed_unread.iter().map(|(repo, why)| Standing {
        id: format!("landed-unread/{repo}"),
        subject: subject(ALL),
        line: format!("landed ancestry of repo {repo} not read ({why})"),
    }));
    next.conditions = conditions::keep(&carry.conditions, standing);
    next.stalled = keys;
    (next, acts)
}

/// What a delivered topic message starts with, before its JSON.
const TOPIC_PREFIX: &str = "topic:";

/// The tasks whose pulse is an edge owner's heartbeat.
pub const HOLD_SWEEP: &str = "hold-sweep";
pub const DEAD_HOLDER_RECLAIM: &str = "dead-holder-reclaim";
pub const BATCHER_LOCAL: &str = "batcher.local";
/// The batchers whose carries name the pool members each refused for an unlanded prerequisite.
pub use crate::watch_throughput::BATCHERS;
/// The task whose carry holds each pr-mode branch's pull request read.
pub const LANDING: &str = "landing";
/// The declared read of the waiting rows' `blocked_by`.
pub const BLOCKED: &str = "blocked";
/// The declared read of every waiting record and the landings, `spira-lc dwell`.
pub const DWELL: &str = "dwell";
/// The declared read of the rounds, for the open ones per repo.
pub const BATCHES: &str = "batches";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrStatus {
    #[default]
    Unread,
    Running,
    Green,
    Red,
    Merged,
}

/// A branch's pull request as the landing task last read it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrRead {
    pub number: u64,
    pub status: PrStatus,
    pub since: u64,
}

/// The open pull request a branch with none of its own waits behind.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waits {
    pub number: u64,
    pub br: String,
}

/// The fields of the landing task's carry read here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LandingCarry {
    pub prs: BTreeMap<String, PrRead>,
    pub waits: BTreeMap<String, Waits>,
}

/// Each lifecycle row's bead mapped to the first prerequisite its `blocked_by` names.
pub fn store_blocks(rows: &[serde_json::Value]) -> BTreeMap<String, String> {
    rows.iter()
        .filter_map(|r| {
            Some((
                r["bead_id"].as_str()?.to_string(),
                r["blocked_by"].get(0)?.as_str()?.to_string(),
            ))
        })
        .collect()
}

fn round_unended(state: &str) -> bool {
    !matches!(state, "LANDED" | "SETTLED" | "ABANDONED" | "DISCARDED")
}

/// Per repo, batches short of a terminal state in any phase; a row naming no repo is skipped.
pub fn open_rounds_by_repo(batches: &[serde_json::Value]) -> BTreeMap<String, u64> {
    let mut by = BTreeMap::new();
    for b in batches {
        let (Some(repo), Some(state)) = (b["repo"].as_str(), b["state"].as_str()) else {
            continue;
        };
        if round_unended(state) {
            *by.entry(repo.to_string()).or_default() += 1;
        }
    }
    by
}

/// What `watch.transitions.unanswered` is asked: when the observe was asked, what it said, and
/// whether it timed out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unasked {
    pub asked_at_ms: u64,
    pub at_ms: u64,
    pub why: String,
    pub timed_out: bool,
}

/// What stood when the observe gave no snapshot: the activation whose window held at the ask or
/// at the answer, the maintenance, and, after a timeout, the part of the observe that was open and
/// whether it was a store read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unanswered {
    pub activation: Option<Activation>,
    pub maintenance: Option<Maintenance>,
    pub open: Option<(String, bool)>,
}

/// The snapshot an observe that answered nothing leaves.
pub fn unanswered(asked: &Unasked, found: &Unanswered) -> Snapshot {
    let (why, not_store) = if asked.timed_out {
        let (open, store) = found
            .open
            .clone()
            .unwrap_or_else(|| ("the observe's phase record could not be read".into(), false));
        (format!("{}{open}", asked.why), !store)
    } else {
        (asked.why.clone(), false)
    };
    Snapshot {
        not_store,
        activation: found.activation.clone(),
        maintenance: found.maintenance.clone(),
        ..blind(&why)
    }
}

/// `snap` with what the declared facts say: each waiting row's prerequisite, under the batchers'
/// refusals; each pr-mode bead's pull request; the open rounds; and the running round as the
/// delivery owner. Rows that cannot be read leave the snapshot BLIND.
pub fn with_facts(mut snap: Snapshot, facts: Result<&Facts, &str>, carry: &Carry) -> Snapshot {
    if snap.readable {
        let rows = facts
            .map_err(str::to_string)
            .and_then(|f| f.read(BLOCKED).map(str::to_string))
            .and_then(|text| {
                serde_json::from_str::<Vec<serde_json::Value>>(&text).map_err(|e| e.to_string())
            });
        match rows {
            Ok(rows) => snap.blocked = store_blocks(&rows),
            Err(why) => {
                snap = Snapshot {
                    activated_at: snap.activated_at,
                    activation: snap.activation.clone(),
                    maintenance: snap.maintenance.clone(),
                    halt: snap.halt.clone(),
                    ..blind(&format!("spira-lc list: {why}"))
                }
            }
        }
    }
    snap.open_rounds = facts.ok().and_then(|f| {
        let batches: Vec<serde_json::Value> = serde_json::from_str(f.read(BATCHES).ok()?).ok()?;
        Some(open_rounds_by_repo(&batches))
    });
    snap.blocked
        .extend(crate::watch_throughput::batcher_blocks(facts));
    let blocked = snap.blocked.clone();
    mark_blocked(&mut snap, &blocked);
    let landing: LandingCarry = carried(facts, LANDING).unwrap_or_default();
    fill_prs(&mut snap, &landing.prs, &landing.waits);
    if let Some(owner) = &carry.round {
        snap.owners.insert(DELIVERY_EDGE.into(), owner.clone());
    }
    snap
}

fn carried<T: serde::de::DeserializeOwned>(facts: Result<&Facts, &str>, task: &str) -> Option<T> {
    facts.ok()?.carry(task).ok().flatten()
}

/// What the observe is asked: the time, the audit window, the gate slots, the release records
/// and repo, what is published, and the dwell this turn fetched (`null` when it could not).
pub fn observe_input(
    cfg: &Config,
    now_ms: u64,
    published: &Published,
    facts: Result<&Facts, &str>,
) -> String {
    let dwell = facts
        .ok()
        .and_then(|f| f.read(DWELL).ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
    conditions::asked_with(
        serde_json::json!({ "now": now_ms / 1000, "window_s": cfg.window_s(), "certify_par": cfg.certify_par, "releases": cfg.releases, "release_repo": cfg.release_repo, "asked_at_ms": now_ms, "dwell": dwell }),
        TAG,
        published,
    )
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |argv: &[&str]| argv.iter().map(|a| decider::Arg::text(a)).collect();
        let mut asks: Vec<Ask> = BATCHERS.iter().map(|b| Ask::carry(b)).collect();
        asks.push(Ask::carry(LANDING));
        asks.push(Ask::read(
            BLOCKED,
            text(&["list", "--state", "SUBMITTED,CERTIFIED"]),
        ));
        asks.push(Ask::read(BATCHES, text(&["list", "--batches"])));
        let mut dwell = text(&["dwell", "--window"]);
        dwell.push(decider::Arg::carried("/dwell_window", "0")); // not a path: a JSON pointer into the carry
        dwell.push(decider::Arg::text("--landed-after"));
        dwell.push(decider::Arg::carried("/dwell_after", "0")); // not a path: a JSON pointer into the carry
        asks.push(Ask::read(DWELL, dwell));
        Decide { asks }
    }
}

fn judged(was: &Carry, snap: Snapshot, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
    let (now_ms, cfg) = (input.now_ms, input.config);
    let snap = with_facts(snap, input.facts, was);
    let (carry, effects) = decide(was, &snap, now_ms, cfg);
    let next_wake_ms = due(&carry, &snap, now_ms, cfg);
    Decision {
        effects,
        carry,
        next_wake_ms,
    }
}

/// `snap` with the beads, horizon and last the dwell answers; each bead keeps the marks the observe
/// made of the same tip.
pub fn with_dwell(mut snap: Snapshot, dwell: &serde_json::Value) -> Result<Snapshot, String> {
    let fresh = snapshot_of(dwell, None, BTreeMap::new())?;
    let marked: BTreeMap<&str, &Bead> = snap.beads.iter().map(|b| (b.id.as_str(), b)).collect();
    let beads = fresh
        .beads
        .into_iter()
        .map(|mut b| {
            if let Some(m) = marked.get(b.id.as_str()).filter(|m| m.tip == b.tip) {
                (b.landed, b.gate, b.pr) = (m.landed, m.gate.clone(), m.pr.clone());
            }
            b
        })
        .collect();
    snap.beads = beads;
    snap.horizon = fresh.horizon;
    snap.last = fresh.last;
    Ok(snap)
}

/// Judges a snapshot on this turn's dwell, once that was asked with the configured window and the
/// release records' `--landed-after`; else carries them and wakes at once.
fn dwelt(was: &Carry, snap: Snapshot, after: u64, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
    let (window, now_ms) = (input.config.window_s(), input.now_ms);
    if (was.dwell_window, was.dwell_after) != (window, after) {
        return Decision {
            effects: vec![Effect::CarryUnjournaled],
            carry: Carry {
                dwell_window: window,
                dwell_after: after,
                ..was.clone()
            },
            next_wake_ms: Some(now_ms),
        };
    }
    let read = input
        .facts
        .map_err(str::to_string)
        .and_then(|f| f.read(DWELL).map(str::to_string))
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).map_err(|e| e.to_string()))
        .and_then(|dwell| with_dwell(snap.clone(), &dwell));
    let snap = read.unwrap_or_else(|why| Snapshot {
        activated_at: snap.activated_at,
        activation: snap.activation.clone(),
        maintenance: snap.maintenance.clone(),
        halt: snap.halt.clone(),
        ..blind(&format!("spira-lc dwell: {why}"))
    });
    judged(was, snap, input)
}

fn unanswered_after(asked: &Asked, why: String, timed_out: bool, now_ms: u64) -> Effect {
    let asked_at_ms = serde_json::from_str::<serde_json::Value>(&asked.input)
        .ok()
        .and_then(|v| v["asked_at_ms"].as_u64())
        .unwrap_or(now_ms);
    let ask = Unasked {
        asked_at_ms,
        at_ms: now_ms,
        why,
        timed_out,
    };
    Effect::Probe(Request {
        name: UNANSWERED.into(),
        key: UNANSWERED.into(),
        input: serde_json::to_string(&ask).unwrap_or_default(),
        deadline_ms: DEADLINE_MS,
    })
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const WATCHES: &'static [decider::Watch] = &[
        decider::Watch::File(decider::Root::Run, "release/machine"),
        decider::Watch::File(decider::Root::Run, "store-maintenance.json"),
        decider::Watch::UnderTo(decider::Root::Run, "rounds-pace", 1),
        decider::Watch::File(decider::Root::Run, "gate-backoff"),
        decider::Watch::File(decider::Root::Run, "gate-admission"),
        decider::Watch::Path("SPIRA_RELEASES"),
        decider::Watch::RepoMap,
    ];

    const TOPICS: &'static [&'static str] =
        &["round/+/+", "gate/+/+", "ref/@land", "world/state"];

    const ROWS: &'static [decider::Row] = &[
        decider::Row::Field("stalled"),
        decider::Row::Map("in_delivery"),
        decider::Row::Map("delivered"),
        decider::Row::Map("unexplained"),
        decider::Row::Map("working_from"),
        decider::Row::Field("halted"),
        decider::Row::Field("resumed_at"),
        decider::Row::Field("dwell_window"),
        decider::Row::Field("dwell_after"),
        decider::Row::Field("conditions"),
        decider::Row::Map("published"),
        decider::Row::Field("logged"),
        decider::Row::Map("events"),
        decider::Row::Field("round"),
        decider::Row::Field("unfinished_since"),
    ];

    fn min_gap_ms(config: &Config) -> u64 {
        config.period_ms()
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Config::read(&|key| values.get(key).map(str::to_string))
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let mut decision = turn(input);
        // Every turn spends the pending wake, so the grace's end is armed again until it passes.
        decision.next_wake_ms = grace_end(&decision.carry, input.config)
            .filter(|end| *end > input.now_ms)
            .into_iter()
            .chain(decision.next_wake_ms)
            .min();
        decision
    }
}

fn turn(input: &Input<'_, Carry, Config>) -> Decision<Carry> {
    let (was, now_ms, cfg) = (input.carried, input.now_ms, input.config);
    let decided = |carry: Carry, effects: Vec<Effect>| Decision {
        effects,
        carry,
        next_wake_ms: None,
    };
    let Event::Answered { asked, outcome } = input.event else {
        if let Event::Woke = input.event {
            let next = Carry {
                round: heard_round(was.round.clone(), input.delivered),
                ..was.clone()
            };
            let observe = Request {
                name: OBSERVE.into(),
                key: OBSERVE.into(),
                input: observe_input(cfg, now_ms, &was.published, input.facts),
                deadline_ms: DEADLINE_MS,
            };
            return decided(next, vec![Effect::Probe(observe)]);
        }
        return decided(was.clone(), vec![]);
    };
    let again = |why: String, timed_out: bool| {
        decided(
            was.clone(),
            vec![unanswered_after(asked, why, timed_out, now_ms)],
        )
    };
    match (asked.name.as_str(), outcome) {
        (OBSERVE, Outcome::Succeeded(body)) => match serde_json::from_str::<Snapshot>(body) {
            Ok(snap) => {
                // An answer that is not the worker's own cut ends the run.
                let was = &Carry {
                    unfinished_since: was.unfinished_since.filter(|_| snap.not_store),
                    ..was.clone()
                };
                match snap.dwell_after {
                    Some(after) if snap.readable => dwelt(was, snap, after, input),
                    _ => judged(was, snap, input),
                }
            }
            Err(e) => again(format!("the observe answer did not parse: {e}"), false),
        },
        (OBSERVE, Outcome::Failed(body)) => again(
            format!(
                "the observe failed: {}",
                body.chars().take(200).collect::<String>()
            ),
            false,
        ),
        (OBSERVE, Outcome::TimedOut { .. }) => {
            again("the observe timed out: ".to_string(), true)
        }
        (UNANSWERED, outcome) => {
            let ask: Unasked = serde_json::from_str(&asked.input).unwrap_or_default();
            let found = match outcome {
                Outcome::Succeeded(body) => serde_json::from_str(body).unwrap_or_default(),
                _ => Unanswered::default(),
            };
            judged(was, unanswered(&ask, &found), input)
        }
        (LOG_APPEND, Outcome::Failed(_) | Outcome::TimedOut { .. }) => decided(
            Carry {
                logged: String::new(),
                ..was.clone()
            },
            vec![],
        ),
        (
            PUBLISH,
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ) => {
            let lost = serde_json::from_str::<Change>(&asked.input)
                .ok()
                .and_then(|lost| resend(&lost, &was.published))
                .map(Effect::Publish);
            decided(was.clone(), lost.into_iter().collect())
        }
        _ => decided(was.clone(), vec![]),
    }
}
