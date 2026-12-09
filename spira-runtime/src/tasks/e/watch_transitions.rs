//! # watch.transitions — the wait at every lifecycle state
//!
//! Every `SPIRA_TRANSITIONS_PERIOD` seconds: read the lifecycle control store (the authority on
//! bead state, through `spira-lc dwell`) and the release machine records, and, when what it
//! tables has changed since the last line written, write one line to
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
//! - SUBMITTED→IN_DELIVERY: the oldest SUBMITTED or CERTIFIED bead waiting for a cut has itself waited `SPIRA_TRANSITIONS_CUT_BOUND` (a SUBMITTED bead whose gate is queued behind full gate slots, backed off by the landing pass, or running inside `SPIRA_GATE_TIMEOUT`, is not waiting, nor is one whose queued non-express gate job a host round holds back, and a SUBMITTED or CERTIFIED bead whose unlanded prerequisite (its row's `blocked_by`, or the batcher's refusal) is itself WORKING, SUBMITTED, CERTIFIED or IN_DELIVERY is waiting on it, not uncovered (the rule is `watchers::dependency`, shared with `watch.throughput`; an idle prerequisite does not excuse the wait, and the page names it and its state)), fewer rounds are open on the repo than `SPIRA_ROUND_MAX_OPEN`, and no Delivered inside the bound. A bead waiting behind a full set of open rounds is queued, not stalled, and the round that just closed has not been closed that long. A held bead, and one whose tip is already on the landing ref, is not waiting and is left out of the SUBMITTED and CERTIFIED rows.
//! - SUBMITTED→LANDED: a SUBMITTED or CERTIFIED bead of a repo whose land mode is `pr` is judged by its pull request (the landing task's read, `landing::PrRead`), not by a gate or a cut. Checks queued or running page nothing while the landing task is observing (inside `SPIRA_TRANSITIONS_TASK_BOUND`); red checks page at once; no pull request, an unread, green or merged one not recorded landed pages after `SPIRA_TRANSITIONS_PR_BOUND`, counted from the read's `since` (from submission without a read). A bead the landing task holds behind another branch's open pull request pages nothing while the landing task is observing and that branch's bead is live; otherwise it pages after the same bound, naming the pull request. Unowned, and not tested against Delivered.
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
//! never an all-clear (`law-absence-needs-a-positive-control`). An observe that fails or times
//! out is BLIND the same way. Inside an activation's store-restart window
//! (`SPIRA_ACTIVATION_STORE_BOUND`), judged at the observe's request or its outcome, an unreadable
//! store, a failed observe and a timed-out one are a `WAIT BLIND` line in the log only, as is an
//! unreadable store under a live maintenance. A BLIND or maintenance line is written when its
//! text differs from the last line written.
//!
//! What stands is held on `watch/transitions/<repo>`, scope `*` and the
//! store's own blindness as `all`: undated asks, rows over their bound, then stalls, each in the
//! words it was first said with. A pass that cannot read keeps what it held and adds BLIND.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_config::process::{cfg, cfg_parse};

use crate::tasks::a::landing::{PrRead, PrStatus, Waits};
use crate::tasks::a::{batcher_local, sentinel_pass};
use crate::tasks::d::pattern;
use crate::watch_topics::{self, Published, Standing};
use crate::watchers::dependency;
use crate::watchers::halt::Halt;
use crate::watchers::standing::hold_sweep;
use crate::watchers::{answered_effect, answers_observe, carried, iso8601, WATCH_PUBLISH};

pub const NAME: &str = "watch.transitions";
pub const STREAM: &str = "watch.transitions";
pub const TICK: EventKindTag = "watch.transitions.tick";
pub const STATE: EventKindTag = "watch.transitions.state";
pub const OBSERVE: &str = "watch.transitions.observe";
pub const LOG_APPEND: &str = "watch.transitions.log_append";
pub const EFFECTS: &[&str] = &[OBSERVE, LOG_APPEND, WATCH_PUBLISH];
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
];
/// The period when the key does not resolve; the handler then refuses, so this only sizes the
/// row's declared cadence.
pub const DEFAULT_PERIOD_MS: u64 = 300_000;
pub const DEADLINE_MS: u64 = 30_000;

/// What an observe's store calls share: the deadline less a margin for the rest of the observe.
pub const STORE_BOUND: std::time::Duration = std::time::Duration::from_millis(DEADLINE_MS - 5_000);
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
    pub heartbeat_bound_s: u64,
    pub task_bound_s: u64,
    pub round_max_open: u64,
    pub releases: std::path::PathBuf,
    pub repo_map: std::path::PathBuf,
    pub activation_bound_s: u64,
    pub run: std::path::PathBuf,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        let period_s: u64 = cfg_parse("SPIRA_TRANSITIONS_PERIOD")?;
        if period_s == 0 {
            return Err("SPIRA_TRANSITIONS_PERIOD must be at least 1".into());
        }
        let cfg = Config {
            period_s,
            working_min: cfg_parse("SPIRA_TRANSITIONS_WORKING_MIN")?,
            submit_bound_s: cfg_parse("SPIRA_TRANSITIONS_SUBMIT_BOUND")?,
            cut_bound_s: cfg_parse("SPIRA_TRANSITIONS_CUT_BOUND")?,
            pr_bound_s: cfg_parse("SPIRA_TRANSITIONS_PR_BOUND")?,
            gate_timeout_s: cfg_parse("SPIRA_GATE_TIMEOUT")?,
            certify_par: cfg_parse("SPIRA_CERTIFY_PAR")?,
            deliver_bound_s: cfg_parse("SPIRA_TRANSITIONS_DELIVER_BOUND")?,
            activate_bound_s: cfg_parse("SPIRA_TRANSITIONS_ACTIVATE_BOUND")?,
            ask_bound_s: cfg_parse("SPIRA_TRANSITIONS_ASK_BOUND")?,
            release_repo: cfg("SPIRA_TRANSITIONS_RELEASE_REPO")?,
            heartbeat_bound_s: cfg_parse("SPIRA_TRANSITIONS_HEARTBEAT_BOUND")?,
            task_bound_s: cfg_parse("SPIRA_TRANSITIONS_TASK_BOUND")?,
            round_max_open: cfg_parse("SPIRA_ROUND_MAX_OPEN")?,
            releases: cfg("SPIRA_RELEASES")?.into(),
            repo_map: cfg("SPIRA_REPO_MAP")?.into(),
            activation_bound_s: cfg_parse("SPIRA_ACTIVATION_STORE_BOUND")?,
            run: cfg("SPIRA_RUN")?.into(),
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

fn git(repo: &str, args: &[&str]) -> Result<String, String> {
    use runtime::ports::Proc;
    let spec = runtime::ports::ProcSpec {
        prog: "git".into(),
        args: ["-C", repo]
            .iter()
            .chain(args)
            .map(|s| s.to_string())
            .collect(),
        stdin: vec![],
        deadline: std::time::Duration::from_secs(5),
    };
    let out = runtime::ports::SysProc.run(&spec)?;
    if out.code != Some(0) {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The ref a landed tip is looked for on: `local/main` when the repo has it, else the repo map's land ref.
pub fn landing_ref(repo: &str) -> String {
    if git(
        repo,
        &["rev-parse", "--verify", "-q", "local/main^{commit}"],
    )
    .is_ok()
    {
        return "local/main".into();
    }
    let home = spira_config::resolve::locate_home_for_process().unwrap_or_default();
    let reg = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
    spira_config::repos::landref(&reg, repo).unwrap_or_else(|| "local/main".into())
}

/// The row's cadence: the configured period, or the default while the key does not resolve.
pub fn cadence_ms() -> u64 {
    Config::pinned().map_or(DEFAULT_PERIOD_MS, |c| c.period_ms())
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
    /// Per repo, the newest `Claim`, `Submit`, `Cut` and `Delivered`, epoch seconds.
    #[serde(default)]
    pub last: BTreeMap<String, BTreeMap<String, u64>>,
    /// The newest release activation, counting the release `current` names from its publication; `None` when there is none.
    #[serde(default)]
    pub activated_at: Option<u64>,
    /// The activation whose store restart may still be under way.
    #[serde(default)]
    pub activation: Option<crate::watchers::Activation>,
    /// A store maintenance whose hold is on.
    #[serde(default)]
    pub maintenance: Option<spira_world::freeze::Maintenance>,
    /// Per repo, the oldest Delivered after `activated_at`.
    #[serde(default)]
    pub landed_after: BTreeMap<String, u64>,
    /// Per repo, rounds in flight in any phase; `None` when they could not be counted.
    #[serde(default)]
    pub open_rounds: Option<BTreeMap<String, u64>>,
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

/// `owner` as the round topics among `delivered` leave it: the progress written last stands, past
/// the end of its round, until a later one is heard.
fn heard_round(owner: Option<Owner>, delivered: &[String]) -> Option<Owner> {
    delivered
        .iter()
        .filter_map(|d| TopicChanged::from_delivery(d))
        .filter_map(|c| spira_pub::round::pass_of(&c.topic, c.payload.as_bytes()))
        .filter_map(|pass| round_owner(&pass.progress.to_string()))
        .fold(owner, |held, new| match held {
            Some(held) if held.beat > new.beat => Some(held),
            _ => Some(new),
        })
}

/// The longest an edge may wait before it pages: two hours.
pub const MAX_BOUND_S: u64 = 7_200;

/// The runtime task whose pulse (`spira_config::ticked`) is the heartbeat of an edge's owner, and
/// the action it takes when the bound expires: the hold sweep raises or resurfaces the
/// ask, the sentinel pass reclaims a silent dwarf's bead, the batcher activates what it lands.
pub const TASK_OWNERS: [(&str, &str); 4] = [
    ("ASK→ANSWERED", hold_sweep::NAME),
    ("WORKING→SUBMITTED", sentinel_pass::NAME),
    ("SUBMITTED→IN_DELIVERY", batcher_local::NAME),
    ("LANDED→ACTIVATED", batcher_local::NAME),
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
    /// The conditions standing, in line order, and what is held on the broker for them.
    pub conditions: Vec<Standing>,
    pub published: Published,
    /// The digest of what the last log line written tabled; empty when the next one is due anyway.
    pub logged: String,
    /// Per repo, the newest time seen of each last event.
    pub events: BTreeMap<String, BTreeMap<String, u64>>,
    /// The running round as its owner, from the progress last heard on `round/`.
    pub round: Option<Owner>,
}

/// One state's waiting work: count and ages, seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Row {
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

fn row_of(mut ages: Vec<u64>) -> Row {
    ages.sort_unstable();
    Row {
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

pub fn table(snap: &Snapshot, scope: &str, now: u64) -> BTreeMap<&'static str, Row> {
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

pub fn row_text(name: &str, r: &Row) -> String {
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
            .chain(host_hold_clause(snap))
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

/// `gate held behind host round: sp-a sp-b` while a host round holds back queued gate jobs.
fn host_hold_clause(snap: &Snapshot) -> Option<String> {
    let mut ids: Vec<&str> = snap
        .beads
        .iter()
        .filter(|b| b.state == "SUBMITTED" && b.gate == Some(Gating::HeldByHostRound))
        .map(|b| b.id.as_str())
        .collect();
    ids.sort_unstable();
    (!ids.is_empty()).then(|| format!("gate held behind host round: {}", ids.join(" ")))
}

/// The newest of each event in `before` or `snap`. An event cannot unhappen, so one `snap` lacks
/// has only left the dwell window.
fn newest_events(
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
        host_hold_clause(snap),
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
const UNATTRIBUTED: &str = "-";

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
/// checks are not waiting while the landing task is observing, red ones wait for nothing.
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
                Some(PrStatus::Red) => true,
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
                "LANDED→ACTIVATED" if scope == cfg.release_repo => snap.landed_after.get(&scope).copied().filter(|l| now.saturating_sub(*l) >= bound).map(|landed| {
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

/// What the observe reads besides the stores: the halt and maintenance markers, the release records and the releases directory, the round's pace files, the gate's backoffs and admission, and the landing refs.
pub fn files(s: &crate::settings::Settings) -> Vec<std::path::PathBuf> {
    let run = &s.world.run_dir;
    let pace = run.join("rounds-pace");
    let repos = std::fs::read_dir(&pace)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir());
    let mut out = vec![
        run.join("release/machine"),
        spira_world::freeze::maintenance_path(run),
        pace,
        run.join("gate-backoff"),
        spira_config::admission::Pool::Gate.dir(run),
    ];
    out.extend(repos);
    out.extend(Config::pinned().map(|c| c.releases));
    out.extend(crate::tasks::repo_map_files(s));
    out.sort();
    out.dedup();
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
        last,
        activated_at,
        activation: None,
        maintenance: None,
        landed_after,
        open_rounds: None,
        owners: BTreeMap::new(),
        halt: None,
        landing_quiet_s: None,
        blocked: BTreeMap::new(),
        working_from: BTreeMap::new(),
        owed: BTreeMap::new(),
    })
}

/// The commit the release `current` names was built from; `None` when there is no such link
/// or its MANIFEST cannot be read.
fn in_effect_commit(releases_dir: &std::path::Path) -> Option<String> {
    release::manifest::Manifest::load(&releases_dir.join("current"))
        .ok()
        .map(|m| m.commit)
}

/// The commits that count as in force: the one `current` names, and the newest the release
/// machine records activated. Either may lag the other, so a landing either contains is live.
fn releases_in_effect(
    releases: &[release::machine::Release],
    current: Option<&String>,
) -> Vec<String> {
    let newest_activated = releases
        .iter()
        .filter_map(|r| {
            let at = r
                .events
                .iter()
                .filter(|e| e.to == release::machine::ReleaseState::Activated)
                .map(|e| e.at)
                .max()?;
            Some((at, r.sha.clone()))
        })
        .max()
        .map(|(_, sha)| sha);
    let mut out: Vec<String> = current.cloned().into_iter().collect();
    out.extend(newest_activated.filter(|s| !out.contains(s)));
    out
}

/// Whether `commit` is an ancestor of `release` (`git merge-base --is-ancestor`),
/// or why it could not be asked.
pub type Ancestor<'a> = &'a dyn Fn(&str, &str) -> Result<bool, String>;

/// The checkout `repo` has in the repo map.
pub fn repo_root(repo_map: &std::path::Path, repo: &str) -> Result<String, String> {
    let text =
        std::fs::read_to_string(repo_map).map_err(|e| format!("{}: {e}", repo_map.display()))?;
    let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), repo.to_string())]);
    let registry = spira_config::repos::Registry::new(Some(&text), &env, std::path::Path::new("/"));
    registry
        .root(repo)
        .map(|r| r.to_string())
        .ok_or_else(|| format!("repo map has no checkout for {repo}"))
}

/// The ancestry test against the checkout `repo` has in the repo map. A commit the checkout
/// does not know is an error, not "not contained".
pub fn repo_ancestor<'a>(
    repo_map: &'a std::path::Path,
    repo: &'a str,
) -> impl Fn(&str, &str) -> Result<bool, String> + 'a {
    move |commit, release| ancestor_in(&repo_root(repo_map, repo)?, commit, release)
}

/// `git merge-base --is-ancestor commit of` in the checkout at `root`.
pub fn ancestor_in(root: &str, commit: &str, of: &str) -> Result<bool, String> {
    match crate::wiki_git::git(
        std::path::Path::new(root),
        &["merge-base", "--is-ancestor", commit, of],
    )? {
        (Some(0), _) => Ok(true),
        (Some(1), _) => Ok(false),
        (code, _) => Err(format!(
            "git merge-base --is-ancestor {commit} {of} exited {code:?}"
        )),
    }
}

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

/// The gate each SUBMITTED bead is in, from the queued and claimed jobs and the gate's admission
/// leases (`who` is the job's branch); `host_round_open` is the host round slot's state. A claimed job with no lease is still waiting for a slot.
pub fn gates_of(
    jobs: &[(landing_pass::gateq::Where, landing_pass::gateq::Job)],
    holders: &[spira_config::admission::Lease],
    host_round_open: bool,
) -> BTreeMap<String, Gating> {
    use landing_pass::gateq::Where;
    jobs.iter()
        .filter(|(w, _)| matches!(w, Where::Inbox | Where::Claimed))
        .map(|(w, j)| {
            let lease = (*w == Where::Claimed)
                .then(|| holders.iter().find(|l| l.who == j.branch))
                .flatten();
            let held = *w == Where::Inbox
                && !crate::tasks::a::gate_worker::startable_now(j.express, host_round_open);
            (
                j.bead.clone(),
                lease.map_or(
                    if held {
                        Gating::HeldByHostRound
                    } else {
                        Gating::Queued
                    },
                    |l| Gating::Running { since: l.since },
                ),
            )
        })
        .collect()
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
fn oldest_unreleased(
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

/// Everything the observe reads from the run volume, read together so a slow volume is one wait
/// that can be passed over, not one per file.
#[derive(Clone, Debug, Default)]
pub struct RunFacts {
    pub releases: Option<Result<Vec<release::machine::Release>, String>>,
    pub current: Option<String>,
    pub pace: Vec<(String, Option<String>)>,
    pub maintenance: Option<spira_world::freeze::Maintenance>,
    pub halt: Option<Halt>,
}

impl RunFacts {
    pub fn read(run_dir: &std::path::Path, releases_dir: &std::path::Path) -> RunFacts {
        RunFacts {
            releases: Some(
                release::machine::all(&run_dir.join("release")).map_err(|e| e.to_string()),
            ),
            current: in_effect_commit(releases_dir),
            pace: read_pace(run_dir),
            maintenance: spira_world::freeze::read_maintenance(run_dir),
            halt: crate::world::read_halt(run_dir),
        }
    }

    fn records(&self) -> &[release::machine::Release] {
        self.releases
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map_or(&[], Vec::as_slice)
    }

    pub fn last_activation(&self) -> Option<u64> {
        crate::watchers::last_activation_in(self.records())
    }

    pub fn current_activation(&self) -> Option<crate::watchers::Activation> {
        crate::watchers::current_activation_in(self.records())
    }
}

/// The snapshot of the lifecycle control store (`dwell` through `lc`), the release machine
/// records as `facts` read them. Anything unreadable, or no
/// release ever recorded, is BLIND rather than an empty table.
pub fn observe(
    facts: &RunFacts,
    release_repo: &str,
    lc: &dyn Fn(&[&str]) -> Result<serde_json::Value, String>,
    ancestor: Ancestor,
    window_s: u64,
    scheduler: Option<&str>,
) -> Snapshot {
    let releases = match facts.releases.clone().unwrap_or_else(|| Ok(vec![])) {
        Ok(r) => r,
        Err(e) => return blind(&format!("release machine records: {e}")),
    };
    if releases.is_empty() {
        return blind("no release machine record under run/release/machine");
    }
    let current = facts.current.clone();
    let recorded = releases
        .iter()
        .flat_map(|r| r.events.iter().map(move |e| (r, e)))
        .filter(|(r, e)| match e.to {
            release::machine::ReleaseState::Activated => true,
            release::machine::ReleaseState::Published => current.as_deref() == Some(r.sha.as_str()),
            _ => false,
        })
        .map(|(_, e)| e.at)
        .max();
    let activated = facts.last_activation();
    let activation = facts.current_activation();
    let blind = |why: &str| Snapshot {
        activated_at: activated,
        activation: activation.clone(),
        maintenance: facts.maintenance.clone(),
        ..blind(why)
    };
    let in_effect = releases_in_effect(&releases, current.as_ref());
    let window = window_s.to_string();
    let after = if current.is_some() {
        0
    } else {
        recorded.unwrap_or(0)
    }
    .to_string();
    let argv = [
        "dwell",
        "--window",
        window.as_str(),
        "--landed-after",
        after.as_str(),
    ];
    let dwell = match lc(&argv) {
        Ok(v) => v,
        Err(e) => return blind(&format!("spira-lc dwell: {e}")),
    };
    let landed = dwell["landed_after"][release_repo]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let unreleased = oldest_unreleased(landed, &in_effect, recorded, ancestor);
    let landed_after = unreleased
        .map(|at| (release_repo.to_string(), at))
        .into_iter()
        .collect();
    let mut snap = snapshot_of(&dwell, recorded, landed_after).unwrap_or_else(|e| blind(&e));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    snap.owners.extend(TASK_OWNERS.iter().map(|(edge, task)| {
        (
            edge.to_string(),
            task_owner(task_overdue_s(scheduler, task, now), now),
        )
    }));
    snap.owed = TASK_OWNERS
        .iter()
        .filter_map(|(edge, task)| Some((edge.to_string(), task_owed_at_s(scheduler, task)?)))
        .collect();
    let batcher_beat = snap.owners.get(CUT_EDGE).and_then(|o| o.beat);
    let pace = pace_owners_of(&facts.pace, batcher_beat);
    let batcher_owed = snap.owed.get(CUT_EDGE).copied();
    snap.owed.extend(
        pace.iter()
            .filter_map(|(key, _)| Some((key.clone(), batcher_owed?))),
    );
    snap.owners.extend(pace);
    snap
}

/// Seconds since `task` observed, by a `scheduler status` reply read at `now` (seconds); no reply
/// is a task that has not.
pub fn task_quiet_s(scheduler: Option<&str>, task: &str, now: u64) -> Option<u64> {
    spira_config::ticked::quiet_secs(scheduler?, task, now.saturating_mul(1000))
}

/// Seconds past due of `task`'s owed wake, by a `scheduler status` reply read at `now` (seconds);
/// no reply, or a task absent from it, is a task that has not beaten.
pub fn task_overdue_s(scheduler: Option<&str>, task: &str, now: u64) -> Option<u64> {
    spira_config::ticked::overdue_secs(scheduler?, task, now.saturating_mul(1000))
}

/// Epoch seconds `task`'s earliest owed wake falls due, by a `scheduler status` reply; none when it owes none.
pub fn task_owed_at_s(scheduler: Option<&str>, task: &str) -> Option<u64> {
    spira_config::ticked::owed_at_secs(scheduler?, task)
}

fn log_line(now_ms: u64, line: &str) -> EffectSpec {
    EffectSpec::keyed(
        LOG_APPEND,
        format!("{NAME}:log:{now_ms}:{:016x}", fnv1a(line)),
        pattern::stamped(now_ms, TAG, line),
        DEADLINE_MS,
    )
}

/// `line`, unless the last line written had the same `facts`.
fn log_on_change(
    carry: &mut Carry,
    acts: &mut Vec<EffectSpec>,
    now_ms: u64,
    facts: &str,
    line: &str,
) {
    let key = runtime::rows::digest(facts);
    if carry.logged != key {
        carry.logged = key;
        acts.push(log_line(now_ms, line));
    }
}

const LOG_TRIM_OVER: usize = 4_000;
const LOG_TRIM_KEEP: usize = 2_000;

/// Appends `line` to `run/transitions.log`, the `transitions|log` read contract. Past
/// `LOG_TRIM_OVER` lines the file is cut to its last `LOG_TRIM_KEEP`.
pub fn log_append(cfg: &Config, line: &str) -> Result<String, String> {
    use std::io::Write;
    if line.is_empty() {
        return Err("watch.transitions: an empty log line is refused".into());
    }
    let path = cfg.run.join("transitions.log");
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(err)?;
    writeln!(f, "{line}").map_err(err)?;
    drop(f);
    let text = std::fs::read_to_string(&path).map_err(err)?;
    let n = text.lines().count();
    if n > LOG_TRIM_OVER {
        let keep: Vec<&str> = text.lines().skip(n - LOG_TRIM_KEEP).collect();
        let tmp = path.with_extension("log.trim");
        std::fs::write(&tmp, keep.join("\n") + "\n").map_err(err)?;
        std::fs::rename(&tmp, &path).map_err(err)?;
    }
    Ok(path.display().to_string())
}

/// Each repo's cut owner under `<run_dir>/rounds-pace/`: the batcher's `beat`, failed by a `pause`.
pub fn pace_owners(run_dir: &std::path::Path, beat: Option<u64>) -> Vec<(String, Owner)> {
    pace_owners_of(&read_pace(run_dir), beat)
}

fn read_pace(run_dir: &std::path::Path) -> Vec<(String, Option<String>)> {
    std::fs::read_dir(run_dir.join("rounds-pace"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read_to_string(e.path().join("pause")).ok(),
            )
        })
        .collect()
}

fn pace_owners_of(pace: &[(String, Option<String>)], beat: Option<u64>) -> Vec<(String, Owner)> {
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
        "dwell" => ("store read: dwell".into(), true),
        "blocked" => ("store read: the prerequisite list".into(), true),
        "open_rounds" => ("store read: the open-rounds list".into(), true),
        "mark_landed" => (format!("landed ancestry (git{git})"), false),
        "mark_gated" => (
            "the gate records (gate queue, admission leases, backoffs)".into(),
            false,
        ),
        _ => ("the observe's own start".into(), false),
    }
}

/// Where the seconds of an open `dwell` went: the run-volume files read before the store call, the call
/// itself, and the rest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DwellParts {
    pub run_volume: f64,
    pub answer: f64,
    pub other: f64,
    pub held: Held,
}

/// Which part of an open `dwell` is the one running.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Held {
    RunVolume,
    Answer,
    After,
}

impl DwellParts {
    /// From seconds into the phase: when it has been open, and when the call began and ended.
    pub fn of(open: f64, call_from: Option<f64>, call_to: Option<f64>) -> Self {
        let Some(from) = call_from.map(|f| f.min(open)) else {
            return DwellParts {
                run_volume: open,
                answer: 0.0,
                other: 0.0,
                held: Held::RunVolume,
            };
        };
        let to = call_to.map_or(open, |t| t.clamp(from, open));
        DwellParts {
            run_volume: from,
            answer: to - from,
            other: open - to,
            held: if call_to.is_none() {
                Held::Answer
            } else {
                Held::After
            },
        }
    }

    pub fn describe(&self) -> String {
        format!(
            "run-volume reads {:.2} s, waiting on the answer {:.2} s, other {:.2} s",
            self.run_volume, self.answer, self.other
        )
    }
}

/// The part a phase is, with an open `dwell` told apart by which of its parts held: only the store's
/// answer is a store read.
pub fn open_part(phase: &str, repo: &str, parts: Option<&DwellParts>) -> (String, bool) {
    match (phase, parts) {
        ("dwell", Some(p)) => match p.held {
            Held::Answer => ("store read: dwell".into(), true),
            Held::After => ("the dwell phase after the call answered".into(), false),
            Held::RunVolume => ("the run-volume reads of the dwell phase".into(), false),
        },
        _ => part_of(phase, repo),
    }
}

/// Where a timed-out observe stood, from the worker's marker, read at `now_ms`: the part open and for how
/// long, the wait before the worker started, or that it had not begun, or that it had answered.
pub fn open_at_timeout(run: &Path, requested_at_ms: u64, now_ms: u64) -> (String, bool) {
    let text = std::fs::read_to_string(run.join(PHASE_MARKER)).unwrap_or_default();
    let mut words = text.split_whitespace();
    let began = words.next().and_then(|w| w.parse::<u64>().ok());
    match (began, words.next()) {
        (Some(began), Some(phase)) if began >= requested_at_ms => match phase {
            "done" => (
                "the observe answered but its answer was not delivered".into(),
                false,
            ),
            _ => {
                let (mut repo, mut at) = ("", std::collections::BTreeMap::new());
                for w in words {
                    match w.split_once('=') {
                        Some((k, v)) => drop(v.parse::<u64>().map(|v| at.insert(k, v))),
                        None => repo = w,
                    }
                }
                let into = |ms: Option<&u64>, since: u64| {
                    ms.map(|m| m.saturating_sub(since) as f64 / 1000.0)
                };
                let since = at.get("since").copied();
                let open = since.map(|s| now_ms.saturating_sub(s) as f64 / 1000.0);
                let parts = since
                    .filter(|_| phase == "dwell")
                    .zip(open)
                    .map(|(s, open)| {
                        DwellParts::of(
                            open,
                            into(at.get("call_from"), s),
                            into(at.get("call_to"), s),
                        )
                    });
                let (part, store) = open_part(phase, repo, parts.as_ref());
                let waited = began.saturating_sub(requested_at_ms) as f64 / 1000.0;
                let mut said = format!("{part} was open");
                if let Some(open) = open {
                    said.push_str(&format!(" for {open:.2} s"));
                }
                said.push_str(&format!(
                    " (the request waited {waited:.2} s before the observe started"
                ));
                if let Some(p) = parts {
                    said.push_str(&format!("; dwell: {}", p.describe()));
                }
                said.push(')');
                (said, store)
            }
        },
        (Some(_), Some(_)) => ("the observe had not yet started".into(), false),
        _ if text.trim().is_empty() => ("the observe had not yet started".into(), false),
        _ => ("the observe's phase record could not be read".into(), false),
    }
}

/// `snap` with each repo's Delivered time no older than `seen`: a landing the audit read missed.
fn with_delivered(snap: &Snapshot, seen: &BTreeMap<String, u64>) -> Snapshot {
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
fn subject(scope: &str) -> String {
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

pub fn decide(
    carry: &Carry,
    snap: &Snapshot,
    now_ms: u64,
    cfg: &Config,
) -> (Carry, Vec<EffectSpec>) {
    let (mut next, mut acts) = judge(carry, snap, now_ms, cfg);
    acts.extend(watch_topics::stand(
        TAG,
        &mut next.published,
        &next.conditions,
        now_ms,
    ));
    (next, acts)
}

fn judge(carry: &Carry, snap: &Snapshot, now_ms: u64, cfg: &Config) -> (Carry, Vec<EffectSpec>) {
    let now = now_ms / 1000;
    let mut next = carry.clone();
    let mut acts = vec![];
    if let Some(h) = &snap.halt {
        next.halted = h.held_text(now);
        next.resumed_at = now;
        return (next, acts);
    }
    next.halted.clear();
    if !snap.readable {
        let orphaned = snap
            .maintenance
            .as_ref()
            .filter(|m| !spira_world::freeze::owner_alive(m));
        watch_topics::drop_orphans(&mut next.conditions, orphaned.map(|m| m.since));
        if let Some(m) = &snap.maintenance {
            if spira_world::freeze::owner_alive(m) {
                let line = crate::watchers::maintenance_wait(m);
                log_on_change(&mut next, &mut acts, now_ms, &line, &line);
            } else {
                watch_topics::lead(
                    &mut next.conditions,
                    watch_topics::orphan(m.since, crate::watchers::maintenance_orphaned(m)),
                );
            }
            return (next, acts);
        }
        if let Some(a) = &snap.activation {
            let line = crate::watchers::restart_wait(a, cfg.activation_bound_s, &snap.why);
            log_on_change(&mut next, &mut acts, now_ms, &line, &line);
            return (next, acts);
        }
        let page = if snap.not_store {
            format!("P0 BLIND: the observe could not finish ({}), so no state's wait is being watched — this is not an all-clear", snap.why)
        } else {
            format!("P0 BLIND: the lifecycle control store cannot be read ({}), so no state's wait is being watched — this is not an all-clear", snap.why)
        };
        watch_topics::lead(&mut next.conditions, blind_condition(page));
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
    let keys: BTreeSet<String> = found.iter().map(Stall::key).collect();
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
    next.conditions = watch_topics::keep(&carry.conditions, standing);
    next.stalled = keys;
    (next, acts)
}

/// An observe pushes how long each of its phases took.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{run_with, Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Metric("spira_observe_phase_seconds_open"),
        drive: |hosted, drive| {
            let releases = drive.settings.world.run_dir.join("release");
            run_with(
                hosted,
                OBSERVE,
                &serde_json::json!({ "window_s": 3600, "certify_par": 1, "releases": releases, "release_repo": drive.settings.world.home_repo }),
            )
        },
    }]
}

pub struct WatchTransitions {
    pub config: Result<Config, String>,
}

impl WatchTransitions {
    pub fn new(config: Config) -> Self {
        WatchTransitions { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        WatchTransitions {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.transitions/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self)
            .with_refused(refused)
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("stalled"),
    runtime::rows::Part::Map {
        name: "in_delivery",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "delivered",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "unexplained",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "working_from",
        drop: &[],
    },
    runtime::rows::Part::Field("halted"),
    runtime::rows::Part::Field("resumed_at"),
    runtime::rows::Part::Field("conditions"),
    runtime::rows::Part::Map {
        name: "published",
        drop: &[],
    },
    runtime::rows::Part::Field("logged"),
    runtime::rows::Part::Map {
        name: "events",
        drop: &[],
    },
    runtime::rows::Part::Field("round"),
];

impl Handler for WatchTransitions {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let cfg = match &self.config {
            Ok(c) => c,
            Err(e) => {
                ctx.event().set("config.refused", e.as_str());
                if ev.kind.tag == TICK {
                    return vec![Command::Timer {
                        at: ev.at + DEFAULT_PERIOD_MS,
                        kind: EventKind::new(TICK, ""),
                    }];
                }
                return vec![];
            }
        };
        if ev.kind.tag == TICK {
            let input = serde_json::json!({ "now": ev.at / 1000, "window_s": cfg.window_s(), "certify_par": cfg.certify_par, "releases": cfg.releases, "release_repo": cfg.release_repo, "asked_at_ms": ev.at });
            let input = watch_topics::asked_with(
                input,
                TAG,
                &carried::<Carry>(view, &ev.stream, STATE).published,
            );
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let next = Carry {
                round: heard_round(carry.round.clone(), ctx.delivered()),
                ..carry.clone()
            };
            let mut out = pattern::tick(ev, OBSERVE, input, DEADLINE_MS, ev.at + cfg.period_ms());
            out.extend(pattern::commands(STATE, &carry, &next, vec![]));
            return out;
        }
        if let Some(again) = watch_topics::again(
            view,
            ev,
            &carried::<Carry>(view, &ev.stream, STATE).published,
        ) {
            return vec![Command::Effect(again)];
        }
        let unwritten = matches!(ev.kind.tag.as_str(), EFFECT_FAILED | EFFECT_TIMED_OUT)
            && answered_effect(view, ev).as_deref() == Some(LOG_APPEND);
        if unwritten {
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let next = Carry {
                logged: String::new(),
                ..carry.clone()
            };
            return pattern::commands(STATE, &carry, &next, vec![]);
        }
        if !answers_observe(view, ev, OBSERVE) {
            return vec![];
        }
        let requested_at = crate::watchers::answered_request_at(view, ev).unwrap_or(ev.at);
        let restarting = || {
            let window = |at: u64| {
                crate::watchers::activation_window(&cfg.run, at / 1000, cfg.activation_bound_s)
            };
            Snapshot {
                maintenance: spira_world::freeze::read_maintenance(&cfg.run),
                activation: window(requested_at).or_else(|| window(ev.at)),
                ..Snapshot::default()
            }
        };
        let blind_with = |why: &str| Snapshot {
            maintenance: restarting().maintenance,
            activation: restarting().activation,
            ..blind(why)
        };
        let blind_not_store = |why: &str| Snapshot {
            not_store: true,
            ..blind_with(why)
        };
        let mut snap = match ev.kind.tag.as_str() {
            EFFECT_SUCCEEDED => serde_json::from_str::<Snapshot>(&ev.kind.body)
                .unwrap_or_else(|e| blind_with(&format!("the observe answer did not parse: {e}"))),
            EFFECT_FAILED => blind_with(&format!(
                "the observe failed: {}",
                ev.kind.body.chars().take(200).collect::<String>()
            )),
            EFFECT_TIMED_OUT => {
                let (open, store) = open_at_timeout(&cfg.run, requested_at, ev.at);
                let why = format!("the observe timed out: {open}");
                if store {
                    blind_with(&why)
                } else {
                    blind_not_store(&why)
                }
            }
            _ => return vec![],
        };
        snap.blocked.extend(crate::tasks::a::batcher_blocks(view));
        let blocked = snap.blocked.clone();
        mark_blocked(&mut snap, &blocked);
        let landing = crate::tasks::a::kit::carry::<crate::tasks::a::landing::Carry>(
            &crate::tasks::a::landing::SHAPE,
            view,
        );
        fill_prs(&mut snap, &landing.prs, &landing.waits);
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        if let Some(owner) = &carry.round {
            snap.owners.insert(DELIVERY_EDGE.into(), owner.clone());
        }
        let (next, acts) = decide(&carry, &snap, ev.at, cfg);
        let mut out = pattern::commands(STATE, &carry, &next, acts);
        out.extend(due(&next, &snap, ev.at, cfg).map(|at| Command::Due { at }));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::e::duerig::*;

    #[test_id(tqaijo7)]
    #[test]
    fn the_log_is_cut_to_its_last_2000_lines_past_4000() {
        let dir = testkit::TempDir::new("transitions-log");
        let mut cfg = Config {
            period_s: 300,
            working_min: 1,
            submit_bound_s: 1,
            cut_bound_s: 1,
            pr_bound_s: 1,
            gate_timeout_s: 1,
            certify_par: 1,
            deliver_bound_s: 1,
            activate_bound_s: 1,
            ask_bound_s: 1,
            release_repo: "r".into(),
            heartbeat_bound_s: 1,
            task_bound_s: 1,
            round_max_open: 1,
            releases: "".into(),
            repo_map: "".into(),
            activation_bound_s: 1,
            run: dir.path().to_path_buf(),
        };
        assert!(log_append(&cfg, "").is_err());
        for i in 0..4_001 {
            log_append(&cfg, &format!("line {i}")).unwrap();
        }
        let text = std::fs::read_to_string(dir.path().join("transitions.log")).unwrap();
        assert_eq!(text.lines().count(), 2_000);
        assert_eq!(text.lines().last(), Some("line 4000"));
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temp file is left behind"
        );
        cfg.run = dir.path().join("missing");
        assert!(log_append(&cfg, "x").is_err());
    }

    const BOUND_S: u64 = 1_000;
    const TASK_BOUND_S: u64 = 300;

    fn config() -> Config {
        Config {
            period_s: 300,
            working_min: 1,
            submit_bound_s: BOUND_S,
            cut_bound_s: BOUND_S + 1,
            pr_bound_s: BOUND_S + 2,
            gate_timeout_s: 500,
            certify_par: 1,
            deliver_bound_s: BOUND_S + 3,
            activate_bound_s: BOUND_S + 4,
            ask_bound_s: BOUND_S + 5,
            release_repo: "r".into(),
            heartbeat_bound_s: 200,
            task_bound_s: TASK_BOUND_S,
            round_max_open: 3,
            releases: "rel".into(),
            repo_map: "map".into(),
            activation_bound_s: 150,
            run: "run".into(),
        }
    }

    fn bead(state: &str, since: u64) -> Bead {
        Bead {
            id: "sp-a".into(),
            repo: "r".into(),
            state: state.into(),
            since,
            ..Bead::default()
        }
    }

    fn readable(beads: Vec<Bead>) -> Snapshot {
        Snapshot {
            readable: true,
            beads,
            horizon: 1,
            ..Snapshot::default()
        }
    }

    fn stalls_found(rig: &runtime::taskrig::TaskRig) -> usize {
        rig.requested()
            .iter()
            .filter(|q| q.name == WATCH_PUBLISH && q.input.contains("STALL"))
            .count()
    }

    fn booted_over(
        now_s: u64,
        answers: Vec<Snapshot>,
    ) -> (&'static crate::tasks::Task, runtime::taskrig::TaskRig) {
        booted(
            NAME,
            WatchTransitions::new(config()).registration(),
            now_s * 1000,
            answers.iter().map(json).collect(),
        )
    }

    fn edge_due(state: &str, since: u64, bound: u64, tweak: impl Fn(&mut Snapshot)) {
        let mut snap = readable(vec![bead(state, since)]);
        tweak(&mut snap);
        let (t, mut rig) = booted_over(since + 10, vec![snap.clone(), snap]);
        assert_eq!(stalls_found(&rig), 0, "{state}: not yet over its bound");
        assert_runs_at(t, &mut rig, (bound - 10) * 1000);
        assert_eq!(stalls_found(&rig), 1, "{state}: stalls at its bound");
    }

    #[test_id(ttxplxp)]
    #[test]
    fn a_working_bead_arms_its_stall_for_the_moment_the_wait_reaches_the_submit_bound() {
        edge_due("WORKING", 100_000, BOUND_S, |_| {});
    }

    #[test_id(tm3z1t0)]
    #[test]
    fn a_waiting_bead_arms_the_cut_stall_for_a_bound_after_it_began_waiting() {
        edge_due("SUBMITTED", 100_000, BOUND_S + 1, |snap| {
            snap.horizon = 100_000 - 50
        });
    }

    #[test_id(tw74mdj)]
    #[test]
    fn an_in_delivery_bead_arms_the_delivery_stall_for_a_bound_after_it_entered() {
        edge_due("IN_DELIVERY", 100_000, BOUND_S + 3, |snap| {
            snap.horizon = 100_000 - 50
        });
    }

    #[test_id(t3oyr5e)]
    #[test]
    fn a_held_ask_arms_the_ask_stall_for_a_bound_after_it_was_raised() {
        edge_due("WORKING", 100_000, BOUND_S + 5, |snap| {
            snap.beads[0] = Bead {
                ask_held: true,
                ask_since: Some(100_000),
                ..bead("REWORK", 100_000)
            };
        });
    }

    #[test_id(t7nftl7)]
    #[test]
    fn a_landing_not_yet_active_arms_the_activation_stall_for_a_bound_after_it_landed() {
        edge_due("WORKING", 100_000, BOUND_S + 4, |snap| {
            snap.beads.clear();
            snap.last.insert("r".into(), BTreeMap::new());
            snap.landed_after.insert("r".into(), 100_000);
        });
    }

    #[test_id(t1drfax)]
    #[test]
    fn a_pull_request_arms_its_stall_for_a_bound_after_it_was_last_read() {
        let pr = PrWait {
            read: Some(PrRead {
                number: 7,
                status: PrStatus::Green,
                since: 100_000,
            }),
            behind: None,
        };
        edge_due("SUBMITTED", 100_000, BOUND_S + 2, |snap| {
            snap.beads[0].pr = Some(pr.clone());
            snap.horizon = 100_000;
        });
    }

    #[test_id(tsek0t7)]
    #[test]
    fn an_owner_that_beats_arms_the_stall_for_the_end_of_its_silence_window() {
        let since = 100_000;
        let mut snap = readable(vec![bead("WORKING", since - 5_000)]);
        let owed = since + 50;
        snap.owners.insert(
            "WORKING→SUBMITTED".into(),
            Owner {
                beat: Some(since + 10),
                failed: None,
            },
        );
        snap.owed.insert("WORKING→SUBMITTED".into(), owed);
        let (t, mut rig) = booted_over(
            since + 10,
            vec![
                snap.clone(),
                Snapshot {
                    owners: BTreeMap::new(),
                    ..snap
                },
            ],
        );
        assert_eq!(stalls_found(&rig), 0, "the owner is acting");
        assert_runs_at(t, &mut rig, (owed + TASK_BOUND_S - since - 10) * 1000);
        assert_eq!(stalls_found(&rig), 1, "its silence lets the stall stand");
    }

    #[test_id(te14ig3)]
    #[test]
    fn a_stall_found_just_after_a_halt_is_paged_a_bound_after_the_halt_lifted() {
        let (halted_at, since) = (200_000, 100_000);
        let halt = Snapshot {
            halt: Some(crate::watchers::halt::Halt {
                since: halted_at,
                why: "test".into(),
            }),
            ..readable(vec![])
        };
        let long = readable(vec![bead("WORKING", since)]);
        let (t, mut rig) = booted_over(halted_at, vec![halt, long.clone(), long]);
        crate::fixture::fixture_config_door();
        assert!(t.topics.contains(&spira_pub::topics::WORLD_STATE));
        let lifted = runtime::TopicChanged {
            topic: spira_pub::topics::WORLD_STATE.into(),
            payload: "{}".into(),
        };
        rig.advance(10_000).unwrap();
        rig.deliver(runtime::TOPIC_STREAM, lifted.kind()).unwrap();
        rig.advance(310_000).unwrap();
        assert_eq!(stalls_found(&rig), 0, "a halt only just ended");
        let remaining = (halted_at + BOUND_S) * 1000 - rig.now();
        assert_runs_at(t, &mut rig, remaining);
        assert_eq!(stalls_found(&rig), 1);
    }

    #[test_id(trh0nd5)]
    #[test]
    fn a_store_restart_for_an_activation_arms_its_page_for_just_past_the_activation_bound() {
        let activation = crate::watchers::Activation {
            sha: "abc".into(),
            since: 10_000,
        };
        let restarting = Snapshot {
            activation: Some(activation),
            why: "down".into(),
            ..Snapshot::default()
        };
        let (t, mut rig) = booted_over(
            10_050,
            vec![
                restarting,
                Snapshot {
                    why: "down".into(),
                    ..Snapshot::default()
                },
            ],
        );
        let blind = |rig: &runtime::taskrig::TaskRig| {
            rig.requested()
                .iter()
                .filter(|q| q.name == WATCH_PUBLISH && q.input.contains("P0 BLIND"))
                .count()
        };
        assert_eq!(blind(&rig), 0);
        assert_runs_at(t, &mut rig, (150 - 50 + 1) * 1000);
        assert_eq!(
            blind(&rig),
            1,
            "the blind page stands once the window is over"
        );
    }

    #[test_id(tp1ewxb)]
    #[test]
    fn a_gate_running_past_its_cap_arms_the_cut_stall_for_the_end_of_the_cap() {
        let (since, gate_since) = (100_000, 100_800);
        let mut snap = readable(vec![Bead {
            gate: Some(Gating::Running { since: gate_since }),
            ..bead("SUBMITTED", since)
        }]);
        snap.horizon = since - 5_000;
        snap.gate_slots_free = 0;
        let (t, mut rig) = booted_over(since + 50, vec![snap.clone(), snap]);
        assert_eq!(stalls_found(&rig), 0, "the gate is live inside its cap");
        assert_runs_at(t, &mut rig, (gate_since + 500 - since - 50) * 1000);
        assert_eq!(
            stalls_found(&rig),
            0,
            "the wait counts from the pass that found it uncovered"
        );
        assert_runs_at(t, &mut rig, (BOUND_S + 1) * 1000);
        assert_eq!(
            stalls_found(&rig),
            1,
            "a cut bound after the cap's end the wait stalls"
        );
    }

    #[test_id(tj1zfiz)]
    #[test]
    fn a_round_progress_owner_arms_the_stall_for_the_end_of_its_heartbeat_window() {
        let since = 100_000;
        let mut snap = readable(vec![bead("IN_DELIVERY", since - 5_000)]);
        snap.horizon = since - 5_000;
        snap.owners.insert(
            DELIVERY_EDGE.into(),
            Owner {
                beat: Some(since + 5),
                failed: None,
            },
        );
        let (t, mut rig) = booted_over(since + 10, vec![snap.clone(), snap]);
        assert_eq!(stalls_found(&rig), 0, "the round is beating");
        assert_runs_at(t, &mut rig, (since + 5 + 200 - since - 10) * 1000);
        assert_eq!(stalls_found(&rig), 1, "its silence lets the stall stand");
    }
}
