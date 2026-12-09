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

use crate::dependency;
use crate::halt::Halt;
use crate::peers;
use crate::peers::{PrRead, PrStatus, Waits};
use task_kernel::pattern;
use task_kernel::watch_topics::{self, Published, Standing};

use task_kernel::answers::{answered_effect, answers_observe, carried, WATCH_PUBLISH};
use task_kernel::time::iso8601;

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
    pub activation: Option<crate::activation::Activation>,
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
    ("ASK→ANSWERED", peers::HOLD_SWEEP),
    ("WORKING→SUBMITTED", peers::SENTINEL_PASS),
    ("SUBMITTED→IN_DELIVERY", peers::BATCHER_LOCAL.name),
    ("LANDED→ACTIVATED", peers::BATCHER_LOCAL.name),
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

fn row_of(mut ages: Vec<u64>) -> StateRow {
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
pub fn files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let run = s.run_dir();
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
    out.extend(task_kernel::dirs::repo_map_files(s));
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
            let held =
                *w == Where::Inbox && !task_kernel::startable_now(j.express, host_round_open);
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
            halt: crate::halt::read_halt(run_dir),
        }
    }

    fn records(&self) -> &[release::machine::Release] {
        self.releases
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map_or(&[], Vec::as_slice)
    }

    pub fn last_activation(&self) -> Option<u64> {
        crate::activation::last_activation_in(self.records())
    }

    pub fn current_activation(&self) -> Option<crate::activation::Activation> {
        crate::activation::current_activation_in(self.records())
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
                let line = crate::activation::maintenance_wait(m);
                log_on_change(&mut next, &mut acts, now_ms, &line, &line);
            } else {
                watch_topics::lead(
                    &mut next.conditions,
                    watch_topics::orphan(m.since, crate::activation::maintenance_orphaned(m)),
                );
            }
            return (next, acts);
        }
        if let Some(a) = &snap.activation {
            let line = crate::activation::restart_wait(a, cfg.activation_bound_s, &snap.why);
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
        let requested_at = task_kernel::answers::answered_request_at(view, ev).unwrap_or(ev.at);
        let restarting = || {
            let window = |at: u64| {
                crate::activation::activation_window(&cfg.run, at / 1000, cfg.activation_bound_s)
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
        snap.blocked.extend(crate::dependency::batcher_blocks(view));
        let blocked = snap.blocked.clone();
        mark_blocked(&mut snap, &blocked);
        let landing = peers::landing_carry(view);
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

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn transitions_snapshot(&self, input: &str) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["lifecycle/", "batches/", "deliveries/", "planning/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: WatchTransitions::boot,
        cadence_ms: |_| cadence_ms(),
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::round::FILTER,
            spira_pub::topics::GATE_JOBS,
            task_kernel::topics::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.transitions_snapshot(&s.input)
            }),
            (LOG_APPEND, |_, _, s| {
                log_append(&Config::pinned()?, &s.input)
            }),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| WatchTransitions::pinned().registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "watch.transitions.log_append",
        runtime::pools::EffectClass::Host,
    ),
    (
        "watch.transitions.observe",
        runtime::pools::EffectClass::Host,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 100_000;
    const NOW_MS: u64 = NOW * 1000;
    const HORIZON: u64 = 90_000;

    fn cfg() -> Config {
        Config {
            period_s: 120,
            working_min: 2,
            submit_bound_s: 600,
            cut_bound_s: 900,
            pr_bound_s: 1200,
            gate_timeout_s: 300,
            certify_par: 2,
            deliver_bound_s: 1000,
            activate_bound_s: 1500,
            ask_bound_s: 700,
            release_repo: "rel".into(),
            heartbeat_bound_s: 120,
            task_bound_s: 60,
            round_max_open: 2,
            releases: "fixture/releases".into(),
            repo_map: "fixture/map".into(),
            activation_bound_s: 90,
            run: "fixture/run".into(),
        }
    }

    fn bead(id: &str, repo: &str, state: &str, since: u64) -> Bead {
        Bead {
            id: id.into(),
            repo: repo.into(),
            state: state.into(),
            since,
            ..Default::default()
        }
    }

    fn snap(beads: Vec<Bead>) -> Snapshot {
        Snapshot {
            readable: true,
            horizon: HORIZON,
            beads,
            ..Default::default()
        }
    }

    fn working_pair(since: u64) -> Snapshot {
        snap(vec![
            bead("w1", "a", "WORKING", since),
            bead("w2", "a", "WORKING", since),
        ])
    }

    fn submitted(since: u64) -> Snapshot {
        snap(vec![bead("s1", "a", "SUBMITTED", since)])
    }

    fn beating(at: u64) -> Owner {
        Owner {
            beat: Some(at),
            failed: None,
        }
    }

    fn edges(s: &[Stall]) -> Vec<(String, String)> {
        s.iter()
            .map(|s| (s.edge.to_string(), s.scope.clone()))
            .collect()
    }

    fn edge(e: &str, scope: &str) -> (String, String) {
        (e.to_string(), scope.to_string())
    }

    fn named(acts: &[EffectSpec], name: &str) -> Vec<EffectSpec> {
        acts.iter().filter(|a| a.name == name).cloned().collect()
    }

    fn ids(c: &Carry) -> Vec<String> {
        c.conditions.iter().map(|s| s.id.clone()).collect()
    }

    fn red_pr(since: u64) -> PrWait {
        PrWait {
            read: Some(PrRead {
                number: 7,
                status: PrStatus::Red,
                since,
            }),
            behind: None,
        }
    }

    #[test_id(tqj0hji)]
    #[test]
    fn percentiles_are_nearest_rank_and_an_empty_row_is_zero() {
        let r = row_of((1..=10).map(|n| n * 10).collect());
        assert_eq!((r.count, r.oldest, r.p50, r.p90), (10, 100, 50, 90));
        assert_eq!(row_of(vec![]), StateRow::default());
        assert_eq!(row_text("READY", &StateRow::default()), "READY 0");
        assert_eq!(row_text("READY", &r), "READY 10 oldest 1m p50 50s p90 1m");
    }

    #[test_id(tm04nu9)]
    #[test]
    fn durations_switch_unit_at_each_boundary() {
        assert_eq!(dur(59), "59s");
        assert_eq!(dur(60), "1m");
        assert_eq!(dur(3_599), "59m");
        assert_eq!(dur(3_600 + 5 * 60), "1h05m");
        assert_eq!(dur(86_400 + 4 * 3_600), "1d04h");
    }

    #[test_id(ttrfi7i)]
    #[test]
    fn a_held_or_landed_submission_is_in_no_waiting_row_and_an_undated_ask_is_in_no_ask_row() {
        let mut held = bead("h", "a", "SUBMITTED", NOW - 50);
        held.held = true;
        let mut landed = bead("l", "a", "CERTIFIED", NOW - 50);
        landed.landed = true;
        let mut asked = bead("k", "a", "READY", NOW - 50);
        asked.ask_held = true;
        asked.ask_since = Some(NOW - 30);
        let mut undated = bead("u", "a", "READY", NOW - 50);
        undated.ask_held = true;
        undated.cannot_tell = Some("no clock".into());
        let s = snap(vec![
            bead("ok", "a", "SUBMITTED", NOW - 50),
            held,
            landed,
            asked,
            undated,
        ]);
        let t = table(&s, ALL, NOW);
        assert_eq!(t["SUBMITTED"].count, 1);
        assert_eq!(t["CERTIFIED"].count, 0);
        assert_eq!(t["ASK"].count, 1);
        assert_eq!(t["ASK"].oldest, 30);
        assert_eq!(t["READY"].count, 2);
        assert_eq!(undated_of(&s), vec![("u", "no clock")]);
    }

    fn undated_of(s: &Snapshot) -> Vec<(&str, &str)> {
        undated(s).into_iter().collect()
    }

    #[test_id(tkxlq7j)]
    #[test]
    fn the_table_of_a_repo_leaves_out_other_repos() {
        let s = snap(vec![
            bead("x", "a", "WORKING", NOW - 10),
            bead("y", "b", "WORKING", NOW - 20),
        ]);
        assert_eq!(table(&s, "a", NOW)["WORKING"].count, 1);
        assert_eq!(table(&s, ALL, NOW)["WORKING"].count, 2);
    }

    #[test_id(t895ksm)]
    #[test]
    fn bounds_that_fit_their_owners_are_accepted() {
        assert_eq!(cfg().bounds_fit_owners(), Ok(()));
    }

    #[test_id(to2ifmp)]
    #[test]
    fn a_bound_past_the_ceiling_is_refused_naming_its_edge() {
        let c = Config {
            deliver_bound_s: MAX_BOUND_S + 1,
            ..cfg()
        };
        let e = c.bounds_fit_owners().unwrap_err();
        assert!(e.contains(DELIVERY_EDGE), "{e}");
    }

    #[test_id(ts54xru)]
    #[test]
    fn a_task_owned_bound_not_past_the_task_window_is_refused() {
        let c = Config {
            cut_bound_s: 60,
            ..cfg()
        };
        assert!(c.bounds_fit_owners().unwrap_err().contains(CUT_EDGE));
        let heartbeat_owned = Config {
            deliver_bound_s: 1,
            ..cfg()
        };
        assert_eq!(heartbeat_owned.bounds_fit_owners(), Ok(()));
    }

    #[test_id(txi6vcw)]
    #[test]
    fn the_audit_window_is_the_longest_bound_but_the_ask_one_and_ten_minutes() {
        assert_eq!(cfg().window_s(), 1500 + 600);
        let c = Config {
            ask_bound_s: 7_000,
            ..cfg()
        };
        assert_eq!(c.window_s(), 1500 + 600);
        assert_eq!(cfg().bound("nonsense"), None);
        assert_eq!(cfg().bound(ASK_EDGE), Some(700));
        assert_eq!(cfg().period_ms(), 120_000);
    }

    #[test_id(tazcv00)]
    #[test]
    fn a_gate_is_live_while_the_worker_has_it_in_hand_and_not_after() {
        let mut b = bead("s", "a", "SUBMITTED", 0);
        assert!(!b.gate_live(1000, 300, 5));
        b.gate = Some(Gating::Queued);
        assert!(b.gate_live(1000, 300, 0));
        assert!(!b.gate_live(1000, 300, 1));
        b.gate = Some(Gating::HeldByHostRound);
        assert!(b.gate_live(1000, 300, 9));
        b.gate = Some(Gating::BackingOff { until: 1001 });
        assert!(b.gate_live(1000, 300, 9));
        assert!(!b.gate_live(1001, 300, 9));
        b.gate = Some(Gating::Running { since: 701 });
        assert!(b.gate_live(1000, 300, 9));
        assert!(!b.gate_live(1001, 300, 9));
    }

    #[test_id(t6lg385)]
    #[test]
    fn a_round_progress_is_a_beat_and_a_stalled_detail_is_a_failed_action() {
        let ok = round_owner(r#"{"updated_at":55,"detail":"cutting"}"#).unwrap();
        assert_eq!(ok, beating(55));
        let bad = round_owner(r#"{"updated_at":55,"detail":"stalled: gate"}"#).unwrap();
        assert_eq!(bad.failed.as_deref(), Some("stalled: gate"));
        assert_eq!(round_owner(r#"{"detail":"x"}"#), None);
        assert_eq!(round_owner("not json"), None);
    }

    #[test_id(t3asml4)]
    #[test]
    fn a_task_owner_beat_is_now_less_how_far_past_due_it_is() {
        assert_eq!(task_owner(Some(30), 100), beating(70));
        assert_eq!(task_owner(Some(500), 100), beating(0));
        assert_eq!(task_owner(None, 100), Owner::default());
    }

    #[test_id(t19jwnt)]
    #[test]
    fn a_standing_pause_is_the_cut_owner_failing_and_names_the_repo_key() {
        let o = pace_owner(Some(9), Some("  disk full \n"));
        assert_eq!(o.failed.as_deref(), Some("paused: disk full"));
        assert_eq!(pace_owner(Some(9), None).failed, None);
        let owners = pace_owners_of(
            &[("a".into(), None), ("b".into(), Some("x".into()))],
            Some(4),
        );
        assert_eq!(owners[0].0, "SUBMITTED→IN_DELIVERY a");
        assert_eq!(owners[1].1.failed.as_deref(), Some("paused: x"));
        assert_eq!(owners[0].1.beat, Some(4));
    }

    #[test_id(t7t4wd3)]
    #[test]
    fn a_snapshot_that_is_not_there_is_unreadable_and_says_why() {
        let b = blind("boom");
        assert!(!b.readable);
        assert_eq!(b.why, "boom");
    }

    #[test_id(tbym8wr)]
    #[test]
    fn working_work_with_no_submit_for_the_bound_is_a_stall_of_its_repo_only() {
        let s = stalls(&working_pair(NOW - 700), NOW, &cfg());
        assert_eq!(edges(&s), vec![edge("WORKING→SUBMITTED", "a")]);
        assert!(s[0].evidence.contains("no Submit while WORKING for 11m"));
    }

    #[test_id(tvszl73)]
    #[test]
    fn working_work_inside_its_bound_or_below_the_minimum_is_not_a_stall() {
        assert!(stalls(&working_pair(NOW - 599), NOW, &cfg()).is_empty());
        let one = snap(vec![bead("w1", "a", "WORKING", NOW - 5000)]);
        assert!(stalls(&one, NOW, &cfg()).is_empty());
    }

    #[test_id(tlo3ll7)]
    #[test]
    fn a_recent_submit_restarts_the_working_wait() {
        let mut s = working_pair(NOW - 700);
        s.last
            .insert("a".into(), BTreeMap::from([("Submit".into(), NOW - 100)]));
        assert!(stalls(&s, NOW, &cfg()).is_empty());
    }

    #[test_id(typx6vy)]
    #[test]
    fn the_working_wait_counts_from_the_spell_not_from_a_reclaimed_beads_entry() {
        let mut s = working_pair(NOW - 10);
        s.working_from.insert("a".into(), NOW - 700);
        assert_eq!(
            edges(&stalls(&s, NOW, &cfg())),
            vec![edge("WORKING→SUBMITTED", "a")]
        );
    }

    #[test_id(tp4ps4p)]
    #[test]
    fn work_spread_over_repos_stalls_as_a_whole_only_where_no_repo_stalls_alone() {
        let s = snap(vec![
            bead("w1", "a", "WORKING", NOW - 700),
            bead("w2", "b", "WORKING", NOW - 700),
        ]);
        assert_eq!(
            edges(&stalls(&s, NOW, &cfg())),
            vec![edge("WORKING→SUBMITTED", ALL)]
        );
    }

    #[test_id(tlmshxe)]
    #[test]
    fn a_submission_unmoved_for_the_cut_bound_is_a_cut_stall_naming_its_oldest() {
        let s = stalls(&submitted(NOW - 1000), NOW, &cfg());
        assert_eq!(edges(&s), vec![edge(CUT_EDGE, "a")]);
        assert!(s[0]
            .evidence
            .contains("oldest uncovered: s1 SUBMITTED 16m (no gate queued or running)"));
        assert!(stalls(&submitted(NOW - 899), NOW, &cfg()).is_empty());
    }

    #[test_id(t6gxv3s)]
    #[test]
    fn a_recent_delivered_in_the_repo_holds_the_cut_stall_back() {
        let mut s = submitted(NOW - 1000);
        s.last.insert(
            "a".into(),
            BTreeMap::from([("Delivered".into(), NOW - 100)]),
        );
        assert!(stalls(&s, NOW, &cfg()).is_empty());
    }

    #[test_id(t342u3x)]
    #[test]
    fn a_full_set_of_open_rounds_covers_the_cut_wait() {
        let mut s = submitted(NOW - 1000);
        s.open_rounds = Some(BTreeMap::from([("a".into(), 2)]));
        assert!(stalls(&s, NOW, &cfg()).is_empty());
        s.open_rounds = Some(BTreeMap::from([("a".into(), 1)]));
        assert_eq!(stalls(&s, NOW, &cfg()).len(), 1);
        s.open_rounds = None;
        assert_eq!(stalls(&s, NOW, &cfg()).len(), 1);
    }

    #[test_id(t1kuull)]
    #[test]
    fn a_bead_with_no_repo_waits_behind_any_repos_full_rounds() {
        let mut s = snap(vec![bead("s1", UNATTRIBUTED, "SUBMITTED", NOW - 1000)]);
        s.open_rounds = Some(BTreeMap::from([("elsewhere".into(), 2)]));
        assert!(stalls(&s, NOW, &cfg()).is_empty());
    }

    #[test_id(twgmwvj)]
    #[test]
    fn a_gate_in_hand_is_not_waiting_but_one_past_its_cap_is_named() {
        let mut s = submitted(NOW - 1000);
        s.beads[0].gate = Some(Gating::Running { since: NOW - 100 });
        assert!(stalls(&s, NOW, &cfg()).is_empty());
        s.beads[0].gate = Some(Gating::Running { since: NOW - 400 });
        let found = stalls(&s, NOW, &cfg());
        assert!(found[0]
            .evidence
            .contains("gate running 6m, past SPIRA_GATE_TIMEOUT 5m"));
    }

    #[test_id(th97c78)]
    #[test]
    fn a_queued_gate_with_a_free_slot_is_named_as_such() {
        let mut s = submitted(NOW - 1000);
        s.gate_slots_free = 1;
        s.beads[0].gate = Some(Gating::Queued);
        let found = stalls(&s, NOW, &cfg());
        assert!(found[0].evidence.contains("(queued, a gate slot free)"));
        s.gate_slots_free = 0;
        assert!(stalls(&s, NOW, &cfg()).is_empty());
    }

    #[test_id(t7f1dd6)]
    #[test]
    fn a_held_bead_a_landed_one_and_one_behind_a_live_prerequisite_are_not_waiting_for_a_cut() {
        let mut held = submitted(NOW - 1000);
        held.beads[0].held = true;
        let mut landed = submitted(NOW - 1000);
        landed.beads[0].landed = true;
        let mut dep = submitted(NOW - 1000);
        dep.beads[0].waits_on = Some("p".into());
        for s in [held, landed, dep] {
            assert!(stalls(&s, NOW, &cfg()).is_empty());
        }
    }

    #[test_id(tpj2ti6)]
    #[test]
    fn an_idle_prerequisite_does_not_excuse_the_cut_wait_and_the_page_names_it() {
        let mut s = snap(vec![
            bead("s1", "a", "SUBMITTED", NOW - 1000),
            bead("p", "a", "REWORK", NOW - 1000),
        ]);
        s.blocked.insert("s1".into(), "p".into());
        let found = stalls(&s, NOW, &cfg());
        assert!(found[0].evidence.contains("blocked by p (REWORK)"));
    }

    #[test_id(ta28buo)]
    #[test]
    fn a_pull_request_with_red_checks_pages_at_once_and_a_running_one_waits_for_the_landing_task() {
        let mut s = submitted(NOW - 10);
        s.beads[0].pr = Some(red_pr(NOW - 5));
        let found = stalls(&s, NOW, &cfg());
        assert_eq!(edges(&found), vec![edge(PR_EDGE, "a")]);
        assert!(found[0].evidence.contains("s1: PR #7 red for 5s"));
        s.beads[0].pr = Some(PrWait {
            read: Some(PrRead {
                number: 7,
                status: PrStatus::Running,
                since: NOW - 5000,
            }),
            behind: None,
        });
        s.landing_quiet_s = Some(10);
        assert!(stalls(&s, NOW, &cfg()).is_empty());
        s.landing_quiet_s = Some(61);
        assert_eq!(edges(&stalls(&s, NOW, &cfg())), vec![edge(PR_EDGE, "a")]);
    }

    #[test_id(tus6cqy)]
    #[test]
    fn a_green_pull_request_not_landed_pages_only_after_its_bound_from_the_read() {
        let mut s = submitted(NOW - 9000);
        let green = |since| PrWait {
            read: Some(PrRead {
                number: 3,
                status: PrStatus::Green,
                since,
            }),
            behind: None,
        };
        s.beads[0].pr = Some(green(NOW - 1199));
        assert!(stalls(&s, NOW, &cfg()).is_empty());
        s.beads[0].pr = Some(green(NOW - 1200));
        assert_eq!(edges(&stalls(&s, NOW, &cfg())), vec![edge(PR_EDGE, "a")]);
    }

    #[test_id(tfkkule)]
    #[test]
    fn a_bead_behind_another_branchs_live_pull_request_waits_while_the_landing_task_observes() {
        let mut s = snap(vec![
            bead("s1", "a", "SUBMITTED", NOW - 5000),
            bead("head", "a", "WORKING", NOW - 5000),
        ]);
        s.beads[0].pr = Some(PrWait {
            read: None,
            behind: Some(Waits {
                number: 9,
                br: "spira/head".into(),
            }),
        });
        s.landing_quiet_s = Some(5);
        assert!(stalls(&s, NOW, &cfg()).is_empty());
        s.landing_quiet_s = None;
        let found = stalls(&s, NOW, &cfg());
        assert!(found[0]
            .evidence
            .contains("waits behind PR #9 (spira/head)"));
    }

    #[test_id(t1c9ekq)]
    #[test]
    fn delivery_unmoved_past_its_bound_with_no_delivered_is_a_stall() {
        let s = snap(vec![bead("d1", "a", "IN_DELIVERY", NOW - 1100)]);
        let found = stalls(&s, NOW, &cfg());
        assert_eq!(edges(&found), vec![edge(DELIVERY_EDGE, "a")]);
        assert!(found[0].evidence.contains("IN_DELIVERY 1 oldest 18m"));
        let young = snap(vec![bead("d1", "a", "IN_DELIVERY", NOW - 999)]);
        assert!(stalls(&young, NOW, &cfg()).is_empty());
    }

    #[test_id(ttrd8lc)]
    #[test]
    fn a_delivered_inside_the_bound_clears_the_delivery_stall() {
        let mut s = snap(vec![bead("d1", "a", "IN_DELIVERY", NOW - 1100)]);
        s.last
            .insert("a".into(), BTreeMap::from([("Delivered".into(), NOW - 10)]));
        assert!(stalls(&s, NOW, &cfg()).is_empty());
    }

    #[test_id(tqhqmht)]
    #[test]
    fn an_ask_unanswered_past_its_bound_is_a_stall_naming_the_beads() {
        let mut b = bead("k1", "a", "READY", NOW - 9000);
        b.ask_held = true;
        b.ask_since = Some(NOW - 800);
        let found = stalls(&snap(vec![b.clone()]), NOW, &cfg());
        assert_eq!(edges(&found), vec![edge(ASK_EDGE, "a")]);
        assert!(found[0].evidence.contains("1 held past 11m unanswered: k1"));
        b.ask_since = Some(NOW - 699);
        assert!(stalls(&snap(vec![b]), NOW, &cfg()).is_empty());
    }

    #[test_id(t5b61gi)]
    #[test]
    fn an_unactivated_landing_pages_for_the_release_repo_alone() {
        let mut s = snap(vec![]);
        s.last.insert("rel".into(), BTreeMap::new());
        s.last.insert("other".into(), BTreeMap::new());
        s.landed_after.insert("rel".into(), NOW - 1600);
        s.landed_after.insert("other".into(), NOW - 1600);
        let found = stalls(&s, NOW, &cfg());
        assert_eq!(edges(&found), vec![edge("LANDED→ACTIVATED", "rel")]);
        assert!(found[0].evidence.contains("last activation never"));
        s.landed_after.insert("rel".into(), NOW - 1499);
        assert!(stalls(&s, NOW, &cfg()).is_empty());
    }

    #[test_id(tteukao)]
    #[test]
    fn an_owner_beating_inside_its_window_with_nothing_failed_quiets_the_page() {
        let mut s = working_pair(NOW - 700);
        s.owners
            .insert("WORKING→SUBMITTED".into(), beating(NOW - 59));
        assert!(stalls(&s, NOW, &cfg()).is_empty());
        s.owners
            .insert("WORKING→SUBMITTED".into(), beating(NOW - 60));
        assert_eq!(stalls(&s, NOW, &cfg()).len(), 1);
    }

    #[test_id(taqb8s9)]
    #[test]
    fn a_failed_action_or_a_silent_owner_does_not_quiet_the_page() {
        let mut s = working_pair(NOW - 700);
        s.owners.insert(
            "WORKING→SUBMITTED".into(),
            Owner {
                beat: Some(NOW - 1),
                failed: Some("x".into()),
            },
        );
        assert_eq!(stalls(&s, NOW, &cfg()).len(), 1);
        s.owners.clear();
        assert_eq!(stalls(&s, NOW, &cfg()).len(), 1);
    }

    #[test_id(ths63va)]
    #[test]
    fn the_delivery_owner_is_judged_by_the_heartbeat_window_not_the_task_window() {
        let mut s = snap(vec![bead("d1", "a", "IN_DELIVERY", NOW - 1100)]);
        s.owners.insert(DELIVERY_EDGE.into(), beating(NOW - 100));
        assert!(stalls(&s, NOW, &cfg()).is_empty());
        s.owners.insert(DELIVERY_EDGE.into(), beating(NOW - 120));
        assert_eq!(stalls(&s, NOW, &cfg()).len(), 1);
    }

    #[test_id(t6f35n5)]
    #[test]
    fn a_repos_own_owner_record_wins_over_the_edges() {
        let mut s = working_pair(NOW - 700);
        s.owners
            .insert("WORKING→SUBMITTED".into(), beating(NOW - 1));
        s.owners
            .insert("WORKING→SUBMITTED a".into(), beating(NOW - 500));
        assert_eq!(stalls(&s, NOW, &cfg()).len(), 1);
    }

    #[test_id(tvu7v27)]
    #[test]
    fn the_cut_of_all_repos_is_owned_only_when_every_waiting_repo_has_a_beating_batcher() {
        let mut s = snap(vec![
            bead("s1", "a", "SUBMITTED", NOW - 1000),
            bead("s2", "b", "SUBMITTED", NOW - 1000),
        ]);
        s.owners.insert(cut_owner_key("a"), beating(NOW - 1));
        assert_eq!(stalls(&s, NOW, &cfg()).len(), 1);
        s.owners.insert(cut_owner_key("b"), beating(NOW - 1));
        assert!(stalls(&s, NOW, &cfg()).is_empty());
        s.owners
            .insert(cut_owner_key("b"), pace_owner(Some(NOW - 1), Some("stop")));
        assert_eq!(edges(&stalls(&s, NOW, &cfg())), vec![edge(CUT_EDGE, "b")]);
    }

    #[test_id(t7ee2no)]
    #[test]
    fn rows_over_their_bound_are_named_and_unbounded_rows_never_are() {
        let s = snap(vec![
            bead("w", "a", "WORKING", NOW - 600),
            bead("r", "a", "READY", NOW - 99_000),
            bead("d", "a", "IN_DELIVERY", NOW - 999),
            bead("s", "a", "SUBMITTED", NOW - 901),
        ]);
        let over: Vec<&str> = over(&s, NOW, &cfg()).into_iter().collect();
        assert_eq!(over, vec!["SUBMITTED", "WORKING"]);
    }

    #[test_id(tsor6o9)]
    #[test]
    fn a_covered_submission_is_not_an_over_row() {
        let mut s = submitted(NOW - 5000);
        s.beads[0].waits_on = Some("p".into());
        assert!(over(&s, NOW, &cfg()).is_empty());
    }

    #[test_id(tl54f24)]
    #[test]
    fn the_table_line_names_every_state_and_each_repos_last_events() {
        let mut s = submitted(NOW - 100);
        s.last.insert(
            "a".into(),
            BTreeMap::from([("Claim".into(), NOW - 120), ("Cut".into(), NOW - 7200)]),
        );
        s.last.insert("rel".into(), BTreeMap::new());
        s.activated_at = Some(NOW - 3600);
        let line = table_line(&s, NOW, &cfg());
        assert!(line.starts_with("WAIT READY 0 | WORKING 0 | SUBMITTED 1 oldest 1m"));
        assert!(line.contains("a: claim 2m submit >2h46m cut 2h00m delivered >2h46m"));
        assert!(line.contains("rel: claim >2h46m"));
        assert!(line.contains("activated 1h00m"));
        assert!(table_line(&snap(vec![]), NOW, &cfg()).contains("no repo has work or events"));
    }

    #[test_id(t4qie1w)]
    #[test]
    fn the_table_line_carries_dependency_pr_host_and_blind_ask_clauses() {
        let mut dep = bead("s1", "a", "SUBMITTED", NOW - 10);
        dep.waits_on = Some("p".into());
        let mut behind = bead("s2", "a", "SUBMITTED", NOW - 10);
        behind.pr = Some(PrWait {
            read: None,
            behind: Some(Waits {
                number: 4,
                br: "spira/x".into(),
            }),
        });
        let mut held = bead("s3", "a", "SUBMITTED", NOW - 10);
        held.gate = Some(Gating::HeldByHostRound);
        let mut ask = bead("k", "a", "READY", NOW - 10);
        ask.cannot_tell = Some("no date".into());
        let line = table_line(&snap(vec![dep, behind, held, ask]), NOW, &cfg());
        assert!(line.contains("s1 waiting on p ()"));
        assert!(line.contains("waits behind PR #4: s2"));
        assert!(line.contains("gate held behind host round: s3"));
        assert!(line.contains("BLIND ASK: no date"));
    }

    #[test_id(tdjmtnz)]
    #[test]
    fn the_newest_event_is_kept_when_a_later_snapshot_forgets_it() {
        let before = BTreeMap::from([(
            "a".to_string(),
            BTreeMap::from([("Cut".to_string(), 50u64), ("Claim".to_string(), 10)]),
        )]);
        let mut s = snap(vec![]);
        s.last
            .insert("a".into(), BTreeMap::from([("Claim".into(), 30)]));
        let out = newest_events(&before, &s);
        assert_eq!(out["a"]["Cut"], 50);
        assert_eq!(out["a"]["Claim"], 30);
        s.last
            .insert("a".into(), BTreeMap::from([("Claim".into(), 5)]));
        assert_eq!(newest_events(&before, &s)["a"]["Claim"], 10);
    }

    #[test_id(twgnezo)]
    #[test]
    fn a_delivered_seen_by_the_carry_is_never_older_than_the_audit_read() {
        let mut s = snap(vec![]);
        s.last
            .insert("a".into(), BTreeMap::from([("Delivered".into(), 40)]));
        let seen = BTreeMap::from([("a".to_string(), 30u64), ("b".to_string(), 20)]);
        let out = with_delivered(&s, &seen);
        assert_eq!(out.last["a"]["Delivered"], 40);
        assert_eq!(out.last["b"]["Delivered"], 20);
    }

    #[test_id(tbp32wk)]
    #[test]
    fn a_tip_on_the_landing_ref_marks_a_bead_landed_and_an_untestable_one_stays_waiting() {
        let mut s = snap(vec![
            bead("a", "r", "SUBMITTED", 1),
            bead("b", "r", "CERTIFIED", 1),
            bead("c", "r", "SUBMITTED", 1),
            bead("d", "r", "WORKING", 1),
        ]);
        for (b, tip) in s.beads.iter_mut().zip(["t1", "t2", "t3", "t4"]) {
            b.tip = Some(tip.into());
        }
        s.beads[3].landed = false;
        mark_landed(&mut s, &|_, tip| match tip {
            "t1" => Ok(true),
            "t2" => Ok(false),
            "t3" => Err("no git".into()),
            _ => Ok(true),
        });
        let landed: Vec<bool> = s.beads.iter().map(|b| b.landed).collect();
        assert_eq!(landed, vec![true, false, false, false]);
    }

    #[test_id(t21v6ax)]
    #[test]
    fn a_submitted_bead_takes_its_gate_else_its_tips_backoff_and_other_states_take_none() {
        let mut s = snap(vec![
            bead("a", "r", "SUBMITTED", 1),
            bead("b", "r", "SUBMITTED", 1),
            bead("c", "r", "SUBMITTED", 1),
            bead("d", "r", "CERTIFIED", 1),
        ]);
        s.beads[1].tip = Some("tb".into());
        let gates = BTreeMap::from([
            ("a".to_string(), Gating::Queued),
            ("d".to_string(), Gating::Queued),
        ]);
        mark_gated(&mut s, &gates, &[("tb".into(), 77)]);
        assert_eq!(s.beads[0].gate, Some(Gating::Queued));
        assert_eq!(s.beads[1].gate, Some(Gating::BackingOff { until: 77 }));
        assert_eq!(s.beads[2].gate, None);
        assert_eq!(s.beads[3].gate, None);
    }

    #[test_id(tjmprr3)]
    #[test]
    fn a_pr_mode_repos_waiting_beads_are_marked_and_filled_from_the_landing_task() {
        let mut s = snap(vec![
            bead("a", "pr", "SUBMITTED", 1),
            bead("b", "plain", "SUBMITTED", 1),
            bead("c", "pr", "WORKING", 1),
        ]);
        mark_prs(&mut s, &|repo| repo == "pr");
        assert!(s.beads[0].pr.is_some());
        assert!(s.beads[1].pr.is_none());
        assert!(s.beads[2].pr.is_none());
        let read = PrRead {
            number: 2,
            status: PrStatus::Green,
            since: 9,
        };
        fill_prs(
            &mut s,
            &BTreeMap::from([("a".to_string(), read)]),
            &BTreeMap::new(),
        );
        assert_eq!(s.beads[0].pr.as_ref().unwrap().read, Some(read));
        assert!(s.beads[1].pr.is_none());
    }

    #[test_id(tgvuxfu)]
    #[test]
    fn only_a_live_prerequisite_marks_a_waiting_bead_as_waiting_on_it() {
        let mut s = snap(vec![
            bead("a", "r", "SUBMITTED", 1),
            bead("live", "r", "WORKING", 1),
            bead("b", "r", "CERTIFIED", 1),
            bead("idle", "r", "REWORK", 1),
            bead("c", "r", "SUBMITTED", 1),
            bead("held", "r", "WORKING", 1),
        ]);
        s.beads[5].held = true;
        let blocked = BTreeMap::from([
            ("a".to_string(), "live".to_string()),
            ("b".to_string(), "idle".to_string()),
            ("c".to_string(), "held".to_string()),
        ]);
        mark_blocked(&mut s, &blocked);
        assert_eq!(s.beads[0].waits_on.as_deref(), Some("live"));
        assert_eq!(s.beads[2].waits_on, None);
        assert_eq!(s.beads[4].waits_on, None);
    }

    #[test_id(t947373)]
    #[test]
    fn a_dwell_answer_becomes_a_snapshot_with_a_deliver_tabled_as_a_cut() {
        let dwell = serde_json::json!({
            "beads": [{"id": "b", "repo": "r", "state": "READY", "since": 5}],
            "horizon": 7,
            "last": {"r": {"Deliver": 40, "Claim": -3, "Submit": null}}
        });
        let s = snapshot_of(&dwell, Some(9), BTreeMap::new()).unwrap();
        assert!(s.readable);
        assert_eq!(s.horizon, 7);
        assert_eq!(s.activated_at, Some(9));
        assert_eq!(s.last["r"]["Cut"], 40);
        assert_eq!(s.last["r"]["Claim"], 0);
        assert!(!s.last["r"].contains_key("Submit"));
        assert_eq!(s.beads[0].id, "b");
    }

    #[test_id(tdx5j43)]
    #[test]
    fn a_dwell_answer_missing_a_part_is_refused_naming_it() {
        let no_beads = serde_json::json!({"horizon": 1, "last": {}});
        assert!(snapshot_of(&no_beads, None, BTreeMap::new())
            .unwrap_err()
            .contains("no beads"));
        let no_horizon = serde_json::json!({"beads": [], "last": {}});
        assert!(snapshot_of(&no_horizon, None, BTreeMap::new())
            .unwrap_err()
            .contains("no horizon"));
        let no_last = serde_json::json!({"beads": [], "horizon": 1});
        assert!(snapshot_of(&no_last, None, BTreeMap::new())
            .unwrap_err()
            .contains("no last"));
        let bad = serde_json::json!({"beads": [{"id": 3}], "horizon": 1, "last": {}});
        assert!(snapshot_of(&bad, None, BTreeMap::new())
            .unwrap_err()
            .contains("unparsed"));
    }

    fn landing(at: i64, commit: &str) -> serde_json::Value {
        serde_json::json!({"at": at, "commit": commit})
    }

    #[test_id(tga2bmw)]
    #[test]
    fn the_oldest_landing_no_release_in_effect_contains_is_when_activation_is_owed() {
        let in_effect = vec!["rel1".to_string()];
        let anc: Ancestor = &|c, _| Ok(c == "old");
        let landed = [landing(10, "old"), landing(20, "new")];
        assert_eq!(oldest_unreleased(&landed, &in_effect, None, anc), Some(20));
    }

    #[test_id(tu0qmkt)]
    #[test]
    fn a_release_containing_the_newest_landing_contains_them_all() {
        let in_effect = vec!["rel1".to_string()];
        let anc: Ancestor = &|c, _| Ok(c == "new");
        let landed = [landing(10, "old"), landing(20, "new")];
        assert_eq!(oldest_unreleased(&landed, &in_effect, None, anc), None);
    }

    #[test_id(tf2f2u4)]
    #[test]
    fn a_landing_whose_ancestry_cannot_be_tested_counts_as_unreleased() {
        let in_effect = vec!["rel1".to_string()];
        let anc: Ancestor = &|_, _| Err("no git".into());
        assert_eq!(
            oldest_unreleased(&[landing(10, "c")], &in_effect, Some(99), anc),
            Some(10)
        );
    }

    #[test_id(tpphjs7)]
    #[test]
    fn with_no_release_in_effect_or_no_commit_a_landing_is_judged_by_the_recorded_activation() {
        let anc: Ancestor = &|_, _| Ok(true);
        let landed = [landing(10, ""), landing(30, "")];
        assert_eq!(
            oldest_unreleased(&landed, &["r".into()], Some(20), anc),
            Some(30)
        );
        assert_eq!(oldest_unreleased(&landed, &[], Some(5), anc), Some(10));
        assert_eq!(oldest_unreleased(&landed, &[], None, anc), Some(10));
        assert_eq!(oldest_unreleased(&landed, &[], Some(30), anc), None);
    }

    #[test_id(t8lpx4h)]
    #[test]
    fn the_releases_in_force_are_the_one_current_names_and_the_newest_activated() {
        use release::machine::{Release, ReleaseEvent, ReleaseState};
        let activated = |sha: &str, at| Release {
            sha: sha.into(),
            events: vec![ReleaseEvent {
                to: ReleaseState::Activated,
                reason: String::new(),
                at,
                restarted: vec![],
            }],
        };
        let cut = Release {
            sha: "cut".into(),
            events: vec![],
        };
        let all = [activated("old", 1), activated("new", 9), cut];
        assert_eq!(
            releases_in_effect(&all, Some(&"cur".to_string())),
            vec!["cur", "new"]
        );
        assert_eq!(
            releases_in_effect(&all, Some(&"new".to_string())),
            vec!["new"]
        );
        assert!(releases_in_effect(&[], None).is_empty());
    }

    #[test_id(t8z6k78)]
    #[test]
    fn a_queued_job_is_queued_a_claimed_one_with_a_lease_runs_and_a_done_one_is_not_gated() {
        use landing_pass::gateq::{Job, Where};
        let job = |bead: &str, branch: &str, express: bool| Job {
            repo: "r".into(),
            branch: branch.into(),
            bead: bead.into(),
            tip: "t".into(),
            fix: false,
            queued: 0,
            priority: 1,
            express,
            deaths: vec![],
        };
        let lease = spira_config::admission::Lease {
            slot: 0,
            pid: 1,
            start: 0,
            who: "br2".into(),
            since: 55,
            waited: 0,
            last: 0,
            weight: 1,
            until: None,
        };
        let jobs = vec![
            (Where::Inbox, job("b1", "br1", false)),
            (Where::Claimed, job("b2", "br2", false)),
            (Where::Claimed, job("b3", "br3", false)),
            (Where::Done, job("b4", "br4", false)),
            (Where::Inbox, job("b5", "br5", true)),
        ];
        let open = gates_of(&jobs, std::slice::from_ref(&lease), true);
        assert_eq!(open["b1"], Gating::HeldByHostRound);
        assert_eq!(open["b2"], Gating::Running { since: 55 });
        assert_eq!(open["b3"], Gating::Queued);
        assert!(!open.contains_key("b4"));
        assert_eq!(open["b5"], Gating::Queued);
        let closed = gates_of(&jobs, &[lease], false);
        assert_eq!(closed["b1"], Gating::Queued);
    }

    #[test_id(tfs2o5a)]
    #[test]
    fn an_open_dwell_is_a_store_read_only_while_the_stores_answer_is_awaited() {
        let waiting = DwellParts::of(10.0, Some(2.0), None);
        assert_eq!(waiting.held, Held::Answer);
        assert_eq!(
            open_part("dwell", "", Some(&waiting)),
            ("store read: dwell".into(), true)
        );
        let after = DwellParts::of(10.0, Some(2.0), Some(6.0));
        assert_eq!(after.held, Held::After);
        assert!(!open_part("dwell", "", Some(&after)).1);
        let before = DwellParts::of(10.0, None, None);
        assert_eq!(before.held, Held::RunVolume);
        assert!(!open_part("dwell", "", Some(&before)).1);
    }

    #[test_id(tmdxs1y)]
    #[test]
    fn dwell_parts_add_up_to_the_open_time_and_a_call_is_clamped_inside_it() {
        let p = DwellParts::of(10.0, Some(2.0), Some(6.0));
        assert_eq!((p.run_volume, p.answer, p.other), (2.0, 4.0, 4.0));
        let late = DwellParts::of(5.0, Some(9.0), None);
        assert_eq!((late.run_volume, late.answer, late.other), (5.0, 0.0, 0.0));
        assert!(p.describe().contains("waiting on the answer 4.00 s"));
    }

    #[test_id(tgmh3cx)]
    #[test]
    fn phases_name_their_part_and_only_the_store_reads_blame_the_store() {
        assert!(part_of("blocked", "").1);
        assert!(part_of("open_rounds", "").1);
        assert!(!part_of("scheduler", "").1);
        assert_eq!(
            part_of("mark_landed", "r"),
            ("landed ancestry (git on repo r)".to_string(), false)
        );
        assert_eq!(part_of("mark_landed", "").0, "landed ancestry (git)");
        assert_eq!(part_of("whatever", "").0, "the observe's own start");
    }

    fn decided(carry: &Carry, s: &Snapshot, at: u64) -> (Carry, Vec<EffectSpec>) {
        decide(carry, s, at * 1000, &cfg())
    }

    #[test_id(tyxn6va)]
    #[test]
    fn a_halted_world_holds_every_edge_and_writes_nothing() {
        let mut s = working_pair(NOW - 700);
        s.halt = Some(Halt {
            since: NOW - 5,
            why: "stop".into(),
        });
        let (next, acts) = decided(&Carry::default(), &s, NOW);
        assert!(acts.is_empty());
        assert!(next.halted.contains("stop"));
        assert_eq!(next.resumed_at, NOW);
        assert!(next.conditions.is_empty());
        assert_eq!(due(&next, &s, NOW_MS, &cfg()), None);
    }

    #[test_id(tgbzy8z)]
    #[test]
    fn the_first_good_pass_writes_the_table_line_once_and_ages_alone_never_rewrite_it() {
        let s = snap(vec![bead("r", "a", "READY", NOW - 10)]);
        let (c1, a1) = decided(&Carry::default(), &s, NOW);
        let logged = named(&a1, LOG_APPEND);
        assert_eq!(logged.len(), 1);
        assert!(logged[0].input.contains("WAIT READY 1 oldest 10s"));
        assert!(logged[0].key.starts_with(&format!("{NAME}:log:{NOW_MS}:")));
        let (c2, a2) = decided(&c1, &s, NOW + 60);
        assert!(a2.is_empty());
        assert_eq!(c2.logged, c1.logged);
    }

    #[test_id(tt4gj4l)]
    #[test]
    fn a_new_bead_in_a_row_writes_a_new_line() {
        let one = snap(vec![bead("r", "a", "READY", NOW - 10)]);
        let (c1, _) = decided(&Carry::default(), &one, NOW);
        let two = snap(vec![
            bead("r", "a", "READY", NOW - 10),
            bead("r2", "a", "READY", NOW - 5),
        ]);
        let (_, acts) = decided(&c1, &two, NOW + 60);
        assert_eq!(named(&acts, LOG_APPEND).len(), 1);
    }

    #[test_id(tuklmnf)]
    #[test]
    fn a_log_line_that_was_not_written_is_written_again_once_the_digest_is_cleared() {
        let s = snap(vec![bead("r", "a", "READY", NOW - 10)]);
        let (c1, _) = decided(&Carry::default(), &s, NOW);
        let cleared = Carry {
            logged: String::new(),
            ..c1
        };
        let (_, acts) = decided(&cleared, &s, NOW + 60);
        assert_eq!(named(&acts, LOG_APPEND).len(), 1);
    }

    #[test_id(txt5bmg)]
    #[test]
    fn crossing_into_a_stall_publishes_one_condition_and_the_next_pass_is_silent() {
        let s = working_pair(NOW - 700);
        let (c1, a1) = decided(&Carry::default(), &s, NOW);
        assert!(ids(&c1).contains(&"stall/WORKING→SUBMITTED a".to_string()));
        assert_eq!(
            c1.stalled,
            BTreeSet::from(["WORKING→SUBMITTED a".to_string()])
        );
        let publish = named(&a1, WATCH_PUBLISH);
        assert_eq!(publish.len(), 1);
        assert!(publish[0].input.contains("P0 STALL WORKING→SUBMITTED (a)"));
        let (c2, a2) = decided(&c1, &s, NOW + 60);
        assert!(a2.is_empty(), "{a2:?}");
        assert_eq!(c2.conditions, c1.conditions);
    }

    #[test_id(t5j7rbk)]
    #[test]
    fn a_stall_that_drains_clears_its_condition_and_publishes_the_clearing_once() {
        let stalled = working_pair(NOW - 700);
        let (c1, _) = decided(&Carry::default(), &stalled, NOW);
        let drained = snap(vec![]);
        let (c2, a2) = decided(&c1, &drained, NOW + 60);
        assert!(c2.stalled.is_empty());
        assert!(c2.conditions.is_empty());
        assert_eq!(named(&a2, WATCH_PUBLISH).len(), 1);
        let (_, a3) = decided(&c2, &drained, NOW + 120);
        assert!(named(&a3, WATCH_PUBLISH).is_empty());
    }

    #[test_id(thvnz2a)]
    #[test]
    fn a_standing_stall_keeps_the_words_it_was_first_said_with() {
        let key = "stall/WORKING→SUBMITTED a";
        let carry = Carry {
            stalled: BTreeSet::from(["WORKING→SUBMITTED a".to_string()]),
            conditions: vec![Standing {
                id: key.into(),
                subject: "a".into(),
                line: "first words".into(),
            }],
            ..Default::default()
        };
        let (next, _) = decided(&carry, &working_pair(NOW - 700), NOW);
        let kept = next.conditions.iter().find(|c| c.id == key).unwrap();
        assert_eq!(kept.line, "first words");
    }

    #[test_id(tzn4v5s)]
    #[test]
    fn the_grace_after_a_halt_holds_back_a_new_stall_page_but_not_a_standing_one() {
        let s = working_pair(NOW - 700);
        let fresh = Carry {
            resumed_at: NOW - 100,
            ..Default::default()
        };
        let (held_back, _) = decided(&fresh, &s, NOW);
        assert!(held_back.stalled.is_empty());
        let standing = Carry {
            stalled: BTreeSet::from(["WORKING→SUBMITTED a".to_string()]),
            ..fresh.clone()
        };
        let (kept, _) = decided(&standing, &s, NOW);
        assert_eq!(kept.stalled.len(), 1);
        let (past, _) = decided(&fresh, &s, NOW + 500);
        assert_eq!(past.stalled.len(), 1);
    }

    #[test_id(t87zh57)]
    #[test]
    fn a_row_over_its_bound_is_held_as_its_own_condition() {
        let s = working_pair(NOW - 650);
        let (c, _) = decided(&Carry::default(), &s, NOW);
        let over = c
            .conditions
            .iter()
            .find(|c| c.id == "over/WORKING")
            .unwrap();
        assert_eq!(over.subject, "all");
        assert!(over.line.starts_with("OVER WORKING 10m (bound 10m)"));
    }

    #[test_id(tt7f1b2)]
    #[test]
    fn an_over_submitted_row_names_what_holds_its_oldest() {
        let (c, _) = decided(&Carry::default(), &submitted(NOW - 1000), NOW);
        let over = c
            .conditions
            .iter()
            .find(|c| c.id == "over/SUBMITTED")
            .unwrap();
        assert!(over.line.contains("oldest uncovered: s1 SUBMITTED 16m"));
    }

    #[test_id(t7dcfr9)]
    #[test]
    fn an_ask_the_store_cannot_date_is_a_blind_condition_on_its_repo() {
        let mut b = bead("k", "a", "READY", NOW - 10);
        b.cannot_tell = Some("no date".into());
        let (c, _) = decided(&Carry::default(), &snap(vec![b]), NOW);
        let ask = c.conditions.iter().find(|c| c.id == "ask/k").unwrap();
        assert_eq!(ask.subject, "a");
        assert_eq!(ask.line, "P0 BLIND: no date");
    }

    #[test_id(tmgsho2)]
    #[test]
    fn an_unreadable_store_is_blind_logged_and_held_once() {
        let s = blind("boom");
        let (c1, a1) = decided(&Carry::default(), &s, NOW);
        assert_eq!(ids(&c1), vec!["blind"]);
        assert!(c1.conditions[0]
            .line
            .contains("the lifecycle control store cannot be read (boom)"));
        let log = named(&a1, LOG_APPEND);
        assert_eq!(log.len(), 1);
        assert!(log[0].input.contains("WAIT BLIND: boom"));
        assert_eq!(named(&a1, WATCH_PUBLISH).len(), 1);
        let (c2, a2) = decided(&c1, &s, NOW + 60);
        assert!(a2.is_empty());
        assert_eq!(c2.conditions, c1.conditions);
    }

    #[test_id(tutk8xj)]
    #[test]
    fn a_failed_observe_is_blind_without_blaming_the_store() {
        let s = Snapshot {
            not_store: true,
            ..blind("timed out")
        };
        let (c, _) = decided(&Carry::default(), &s, NOW);
        assert!(c.conditions[0]
            .line
            .contains("the observe could not finish (timed out)"));
        assert!(!c.conditions[0].line.contains("control store"));
    }

    #[test_id(tym6brc)]
    #[test]
    fn a_blind_that_reads_again_is_cleared_and_the_table_line_returns() {
        let (c1, _) = decided(&Carry::default(), &blind("boom"), NOW);
        let (c2, a2) = decided(&c1, &snap(vec![]), NOW + 60);
        assert!(c2.conditions.is_empty());
        assert_eq!(named(&a2, WATCH_PUBLISH).len(), 1);
        assert_eq!(named(&a2, LOG_APPEND).len(), 1);
    }

    #[test_id(tdkaier)]
    #[test]
    fn a_blind_pass_keeps_what_it_held_and_adds_blind() {
        let (c1, _) = decided(&Carry::default(), &working_pair(NOW - 700), NOW);
        let (c2, _) = decided(&c1, &blind("boom"), NOW + 60);
        assert!(ids(&c2).contains(&"stall/WORKING→SUBMITTED a".to_string()));
        assert_eq!(ids(&c2)[0], "blind");
        assert_eq!(c2.stalled, c1.stalled);
    }

    #[test_id(t10jjvs)]
    #[test]
    fn an_unreadable_store_inside_an_activation_restart_is_a_log_line_only() {
        let s = Snapshot {
            activation: Some(crate::activation::Activation {
                sha: "abcdef".into(),
                since: NOW - 10,
            }),
            ..blind("down")
        };
        let (c1, a1) = decided(&Carry::default(), &s, NOW);
        assert!(c1.conditions.is_empty());
        assert!(named(&a1, WATCH_PUBLISH).is_empty());
        let log = named(&a1, LOG_APPEND);
        assert_eq!(log.len(), 1);
        assert!(log[0]
            .input
            .contains("store restarting for activation of abcdef"));
        let (_, a2) = decided(&c1, &s, NOW + 30);
        assert!(a2.is_empty());
    }

    #[test_id(t4e3v6u)]
    #[test]
    fn a_bead_seen_to_leave_delivery_counts_as_delivered_for_its_repo() {
        let carry = Carry {
            in_delivery: BTreeMap::from([("gone".to_string(), "a".to_string())]),
            ..Default::default()
        };
        let s = snap(vec![bead("still", "b", "IN_DELIVERY", NOW - 10)]);
        let (next, _) = decided(&carry, &s, NOW);
        assert_eq!(next.delivered["a"], NOW);
        assert_eq!(
            next.in_delivery,
            BTreeMap::from([("still".to_string(), "b".to_string())])
        );
    }

    #[test_id(tz7efj3)]
    #[test]
    fn a_delivered_older_than_the_audit_horizon_is_forgotten() {
        let carry = Carry {
            delivered: BTreeMap::from([
                ("old".to_string(), HORIZON - 1),
                ("kept".to_string(), HORIZON),
            ]),
            ..Default::default()
        };
        let (next, _) = decided(&carry, &snap(vec![]), NOW);
        assert_eq!(next.delivered.keys().collect::<Vec<_>>(), vec!["kept"]);
    }

    #[test_id(tnk1c3s)]
    #[test]
    fn a_delivery_the_audit_missed_still_holds_back_the_cut_stall() {
        let carry = Carry {
            in_delivery: BTreeMap::from([("gone".to_string(), "a".to_string())]),
            ..Default::default()
        };
        let (next, _) = decided(&carry, &submitted(NOW - 1000), NOW);
        assert!(next.stalled.is_empty());
        let (without, _) = decided(&Carry::default(), &submitted(NOW - 1000), NOW);
        assert_eq!(without.stalled.len(), 1);
    }

    #[test_id(tkpwrov)]
    #[test]
    fn a_waiting_beads_wait_is_unexplained_from_zero_then_from_when_an_explanation_ended() {
        let s = submitted(NOW - 1000);
        let (first, _) = decided(&Carry::default(), &s, NOW);
        assert_eq!(first.unexplained["s1"], Some(0));
        let (again, _) = decided(&first, &s, NOW + 60);
        assert_eq!(again.unexplained["s1"], Some(0));
        let mut explained = s.clone();
        explained.beads[0].waits_on = Some("p".into());
        let (covered, _) = decided(&first, &explained, NOW + 60);
        assert_eq!(covered.unexplained["s1"], None);
        let (resumed, _) = decided(&covered, &s, NOW + 120);
        assert_eq!(resumed.unexplained["s1"], Some(NOW + 120));
    }

    #[test_id(tsuzyn3)]
    #[test]
    fn a_wait_an_explanation_just_ended_restarts_its_count_so_no_cut_stall_yet() {
        let s = submitted(NOW - 5000);
        let covered = Carry {
            unexplained: BTreeMap::from([("s1".to_string(), None)]),
            ..Default::default()
        };
        let (next, _) = decided(&covered, &s, NOW);
        assert!(next.stalled.is_empty());
        let later = decide(&next, &s, (NOW + 901) * 1000, &cfg()).0;
        assert_eq!(later.stalled.len(), 1);
    }

    #[test_id(tdgh6z0)]
    #[test]
    fn a_working_spell_survives_a_reclaim_and_ends_with_the_work() {
        let carry = Carry {
            working_from: BTreeMap::from([
                ("a".to_string(), NOW - 5000),
                ("b".to_string(), NOW - 9),
            ]),
            ..Default::default()
        };
        let (next, _) = decided(&carry, &working_pair(NOW - 10), NOW);
        assert_eq!(next.working_from["a"], NOW - 5000);
        assert_eq!(next.working_from[ALL], NOW - 10);
        assert!(!next.working_from.contains_key("b"));
    }

    #[test_id(t82y6pg)]
    #[test]
    fn due_asks_for_nothing_while_halted_or_when_unreadable_with_no_restart() {
        let mut halted = working_pair(NOW - 100);
        halted.halt = Some(Halt {
            since: 1,
            why: "x".into(),
        });
        assert_eq!(due(&Carry::default(), &halted, NOW_MS, &cfg()), None);
        assert_eq!(due(&Carry::default(), &blind("x"), NOW_MS, &cfg()), None);
    }

    #[test_id(thms826)]
    #[test]
    fn due_wakes_unreadable_when_the_activation_window_closes() {
        let s = Snapshot {
            activation: Some(crate::activation::Activation {
                sha: "a".into(),
                since: NOW - 10,
            }),
            ..blind("down")
        };
        assert_eq!(
            due(&Carry::default(), &s, NOW_MS, &cfg()),
            Some((NOW - 10 + 90 + 1) * 1000)
        );
        let past = Snapshot {
            activation: Some(crate::activation::Activation {
                sha: "a".into(),
                since: NOW - 100,
            }),
            ..blind("down")
        };
        assert_eq!(due(&Carry::default(), &past, NOW_MS, &cfg()), None);
    }

    #[test_id(tirhuj0)]
    #[test]
    fn due_wakes_working_work_when_its_submit_bound_lapses() {
        assert_eq!(
            due(&Carry::default(), &working_pair(NOW - 100), NOW_MS, &cfg()),
            Some((NOW + 500) * 1000)
        );
    }

    #[test_id(tueccu7)]
    #[test]
    fn due_counts_the_working_wait_from_the_later_submit() {
        let mut s = working_pair(NOW - 100);
        s.last
            .insert("a".into(), BTreeMap::from([("Submit".into(), NOW - 50)]));
        assert_eq!(
            due(&Carry::default(), &s, NOW_MS, &cfg()),
            Some((NOW + 550) * 1000)
        );
    }

    #[test_id(t5d60jt)]
    #[test]
    fn due_wakes_a_waiting_submission_when_its_cut_bound_lapses_and_never_for_a_past_moment() {
        assert_eq!(
            due(&Carry::default(), &submitted(NOW - 100), NOW_MS, &cfg()),
            Some((NOW + 800) * 1000)
        );
        assert_eq!(
            due(&Carry::default(), &submitted(NOW - 5000), NOW_MS, &cfg()),
            None
        );
    }

    #[test_id(ttqd5se)]
    #[test]
    fn due_has_no_cut_wake_for_a_covered_submission() {
        let mut s = submitted(NOW - 100);
        s.beads[0].waits_on = Some("p".into());
        assert_eq!(due(&Carry::default(), &s, NOW_MS, &cfg()), None);
    }

    #[test_id(t0hxend)]
    #[test]
    fn due_wakes_delivery_and_ask_and_activation_at_their_bounds() {
        let delivery = snap(vec![bead("d", "a", "IN_DELIVERY", NOW - 100)]);
        assert_eq!(
            due(&Carry::default(), &delivery, NOW_MS, &cfg()),
            Some((NOW + 900) * 1000)
        );
        let mut ask = bead("k", "a", "READY", NOW - 500);
        ask.ask_held = true;
        ask.ask_since = Some(NOW - 100);
        assert_eq!(
            due(&Carry::default(), &snap(vec![ask]), NOW_MS, &cfg()),
            Some((NOW + 600) * 1000)
        );
        let mut landed = snap(vec![]);
        landed.last.insert("rel".into(), BTreeMap::new());
        landed.landed_after.insert("rel".into(), NOW - 100);
        assert_eq!(
            due(&Carry::default(), &landed, NOW_MS, &cfg()),
            Some((NOW + 1400) * 1000)
        );
    }

    #[test_id(txgnsir)]
    #[test]
    fn due_wakes_a_pull_request_wait_from_its_read_else_from_submission() {
        let mut s = submitted(NOW - 100);
        s.beads[0].pr = Some(PrWait::default());
        assert_eq!(
            due(&Carry::default(), &s, NOW_MS, &cfg()),
            Some((NOW + 1100) * 1000)
        );
        s.beads[0].pr = Some(PrWait {
            read: Some(PrRead {
                number: 1,
                status: PrStatus::Green,
                since: NOW - 20,
            }),
            behind: None,
        });
        assert_eq!(
            due(&Carry::default(), &s, NOW_MS, &cfg()),
            Some((NOW + 1180) * 1000)
        );
    }

    #[test_id(t9gl3hy)]
    #[test]
    fn due_wakes_when_a_running_gate_passes_its_cap_or_a_backoff_ends() {
        let mut running = submitted(NOW - 100);
        running.beads[0].gate = Some(Gating::Running { since: NOW - 100 });
        assert_eq!(
            due(&Carry::default(), &running, NOW_MS, &cfg()),
            Some((NOW + 200) * 1000)
        );
        let mut backoff = submitted(NOW - 100);
        backoff.beads[0].gate = Some(Gating::BackingOff { until: NOW + 30 });
        assert_eq!(
            due(&Carry::default(), &backoff, NOW_MS, &cfg()),
            Some((NOW + 30) * 1000)
        );
    }

    #[test_id(tt2vd0f)]
    #[test]
    fn due_wakes_when_an_owner_goes_silent_by_its_kind_of_window() {
        let mut s = snap(vec![]);
        s.owners.insert(DELIVERY_EDGE.into(), beating(NOW - 10));
        assert_eq!(
            due(&Carry::default(), &s, NOW_MS, &cfg()),
            Some((NOW + 110) * 1000)
        );
        let mut task = snap(vec![]);
        task.owners.insert("WORKING→SUBMITTED".into(), beating(NOW));
        assert_eq!(due(&Carry::default(), &task, NOW_MS, &cfg()), None);
        task.owed.insert("WORKING→SUBMITTED".into(), NOW + 5);
        assert_eq!(
            due(&Carry::default(), &task, NOW_MS, &cfg()),
            Some((NOW + 65) * 1000)
        );
    }

    #[test_id(tictm0d)]
    #[test]
    fn due_ignores_an_owner_whose_action_failed() {
        let mut s = snap(vec![]);
        s.owners.insert(
            DELIVERY_EDGE.into(),
            Owner {
                beat: Some(NOW - 10),
                failed: Some("x".into()),
            },
        );
        assert_eq!(due(&Carry::default(), &s, NOW_MS, &cfg()), None);
    }

    #[test_id(teqoze7)]
    #[test]
    fn due_after_a_halt_waits_out_the_grace_of_each_stalled_edge() {
        let carry = Carry {
            resumed_at: NOW - 100,
            ..Default::default()
        };
        assert_eq!(
            due(&carry, &working_pair(NOW - 700), NOW_MS, &cfg()),
            Some((NOW - 100 + 600) * 1000)
        );
    }

    #[test_id(tr3xpji)]
    #[test]
    fn due_takes_the_earliest_of_the_moments_that_lapse() {
        let mut s = working_pair(NOW - 100);
        s.beads.push(bead("d", "a", "IN_DELIVERY", NOW - 100));
        assert_eq!(
            due(&Carry::default(), &s, NOW_MS, &cfg()),
            Some((NOW + 500) * 1000)
        );
    }

    fn rig_for(snap: &Snapshot, log: Result<String, String>) -> runtime::taskrig::TaskRig {
        let body = serde_json::to_string(snap).unwrap();
        runtime::taskrig::TaskRig::new(1, WatchTransitions::new(cfg()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(body.clone()))
            .double(LOG_APPEND, move |_| log.clone())
            .double(WATCH_PUBLISH, |_| Ok("published".into()))
    }

    fn started(rig: &mut runtime::taskrig::TaskRig) {
        rig.advance(1_000_000).unwrap();
        let (_, stream, kind) = WatchTransitions::boot();
        rig.tick(stream, kind).unwrap();
    }

    fn asked(rig: &runtime::taskrig::TaskRig, name: &str) -> Vec<String> {
        rig.requested()
            .iter()
            .filter(|r| r.name == name)
            .map(|r| r.input.clone())
            .collect()
    }

    fn state_of(rig: &runtime::taskrig::TaskRig) -> Carry {
        let ev = rig
            .journaled()
            .into_iter()
            .rev()
            .find(|e| e.kind.tag == STATE)
            .expect("a carry was recorded");
        serde_json::from_str(&ev.kind.body).unwrap()
    }

    fn stalled_at_rig_time() -> Snapshot {
        Snapshot {
            horizon: 0,
            ..working_pair(100)
        }
    }

    #[test_id(tctlnt1)]
    #[test]
    fn a_tick_asks_the_observe_for_the_audit_window_and_arms_the_next_tick_one_period_on() {
        let mut rig = rig_for(
            &Snapshot {
                readable: true,
                ..Default::default()
            },
            Ok("p".into()),
        );
        started(&mut rig);
        let obs = asked(&rig, OBSERVE);
        assert_eq!(obs.len(), 1);
        let input: serde_json::Value = serde_json::from_str(&obs[0]).unwrap();
        assert_eq!(input["window_s"], 2100);
        assert_eq!(input["release_repo"], "rel");
        assert_eq!(input["now"], 1000);
        rig.advance(cfg().period_ms() - 1).unwrap();
        assert_eq!(asked(&rig, OBSERVE).len(), 1);
        rig.advance(1).unwrap();
        assert_eq!(asked(&rig, OBSERVE).len(), 2);
    }

    #[test_id(tmao8u5)]
    #[test]
    fn an_observe_answer_with_a_stall_logs_the_table_publishes_the_page_and_records_it() {
        let mut rig = rig_for(&stalled_at_rig_time(), Ok("p".into()));
        started(&mut rig);
        let log = asked(&rig, LOG_APPEND);
        assert_eq!(log.len(), 1);
        assert!(log[0].contains("WAIT"));
        let publish = asked(&rig, WATCH_PUBLISH);
        assert_eq!(publish.len(), 1);
        assert!(publish[0].contains("P0 STALL WORKING→SUBMITTED (a)"));
        let carry = state_of(&rig);
        assert_eq!(
            carry.stalled,
            BTreeSet::from(["WORKING→SUBMITTED a".to_string()])
        );
        assert!(!carry.logged.is_empty());
    }

    #[test_id(tvteyyl)]
    #[test]
    fn a_log_line_the_log_would_not_take_is_forgotten_so_the_next_pass_writes_it() {
        let mut rig = rig_for(&stalled_at_rig_time(), Err("disk full".into()));
        started(&mut rig);
        assert_eq!(state_of(&rig).logged, "");
        rig.advance(cfg().period_ms()).unwrap();
        assert_eq!(asked(&rig, LOG_APPEND).len(), 2);
    }

    #[test_id(thowaym)]
    #[test]
    fn a_written_log_line_is_not_written_again_while_the_facts_stand() {
        let mut rig = rig_for(&stalled_at_rig_time(), Ok("p".into()));
        started(&mut rig);
        rig.advance(cfg().period_ms()).unwrap();
        assert_eq!(asked(&rig, OBSERVE).len(), 2);
        assert_eq!(asked(&rig, LOG_APPEND).len(), 1);
        assert_eq!(asked(&rig, WATCH_PUBLISH).len(), 1);
    }

    #[test_id(t0ajx79)]
    #[test]
    fn a_refused_config_asks_no_observe_and_retries_its_tick_at_the_default_period() {
        let reg = WatchTransitions {
            config: Err("bad".into()),
        }
        .registration();
        let mut rig = runtime::taskrig::TaskRig::new(1, reg).unwrap();
        let (_, stream, kind) = WatchTransitions::boot();
        rig.tick(stream, kind).unwrap();
        rig.advance(DEFAULT_PERIOD_MS * 3).unwrap();
        assert!(asked(&rig, OBSERVE).is_empty());
        assert!(asked(&rig, LOG_APPEND).is_empty());
    }
}
