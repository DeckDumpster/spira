//! What `landing` decides for the repositories that land by pull request: each `spira/*` branch
//! whose bead is handed on is rebased, confined, force-pushed and has its pull request opened and
//! armed, and a merged or closed pull request is recorded. The lifecycle rows and content of the
//! beads the branches name are declared facts; everything git, the forge and the holders say is
//! the observe's answer.

use std::collections::{BTreeMap, BTreeSet};

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, ForgeKind, Input, Outcome, Request, Row,
    Values, Watch,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "landing";
pub const STREAM: &str = "task.landing";
pub const TICK: &str = "landing.tick";
pub const STATE: &str = "landing.state";
/// A pull request on one of its branches changed state: the forge is read now.
pub const LAND_WANTED: &str = "landing.wanted";
pub const OBSERVE: &str = "landing.observe";
pub const FETCH: &str = "landing.fetch";
pub const DELIVER_PR_MERGED: &str = "landing.deliver_pr_merged";
pub const DELIVER_BY_CONTENT: &str = "landing.deliver_by_content";
pub const REOPEN: &str = "landing.reopen";
pub const EVENT: &str = "landing.event";
pub const ASK: &str = "landing.ask";
pub const REBASE: &str = "landing.rebase";
pub const CONFINE: &str = "landing.confine";
pub const FORCE_PUSH: &str = "landing.force_push";
pub const PR_CREATE: &str = "landing.pr_create";
pub const PR_AUTOMERGE: &str = "landing.pr_automerge";

/// The lifecycle rows of the beads the carry names, by id.
pub const ROWS: &str = "rows";
/// The content of the beads the carry names, by id.
pub const CONTENT: &str = "content";
/// What the carry's `asking` holds when it names no bead.
pub const NO_IDS: &str = "none";

pub const CADENCE_MS: u64 = 90_000;
pub const OBSERVE_DEADLINE_MS: u64 = 60_000;
pub const PR_REFRESH_MAX_KEY: &str = "SPIRA_PR_REFRESH_MAX";
pub const HOME_REPO_KEY: &str = "SPIRA_HOME_REPO";
/// A pull request refreshed this many times is asked about rather than rebased again, when the
/// key holds no number.
pub const PR_REFRESH_MAX: u32 = 5;

/// Each request the decider asks for and its deadline.
pub const ACTS: &[(&str, u64)] = &[
    (DELIVER_PR_MERGED, 5_000),
    (DELIVER_BY_CONTENT, 5_000),
    (REOPEN, 5_000),
    (ASK, 10_000),
    (REBASE, 120_000),
    (CONFINE, 60_000),
    (FORCE_PUSH, 60_000),
    (PR_CREATE, 30_000),
    (PR_AUTOMERGE, 30_000),
];

/// A branch's bead, as the content store and the lifecycle row report it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadRow {
    pub id: String,
    pub repo: String,
    pub handed_on: bool,
    pub superseded: bool,
    pub priority: u8,
    pub closed_at_ms: Option<u64>,
    pub version: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    #[default]
    None,
    Open,
    Merged,
    Closed,
}

/// What the checks on a branch's pull request say.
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

/// A branch's pull request as last read: its number, its status, and the time since which that
/// number and status have held (epoch seconds; the observe leaves it for the decider to set).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrRead {
    pub number: u64,
    pub status: PrStatus,
    pub since: u64,
}

/// `pr-checks` lines (`<STATUS> <CONCLUSION> <name>`) as one status: any check not COMPLETED is
/// running, all COMPLETED with SUCCESS, NEUTRAL or SKIPPED is green, any other conclusion is red,
/// no lines is unread.
pub fn checks_status(lines: &str) -> PrStatus {
    let checks: Vec<(&str, &str)> = lines
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some((f.next()?, f.next().unwrap_or("")))
        })
        .collect();
    if checks.is_empty() {
        PrStatus::Unread
    } else if checks.iter().any(|(status, _)| *status != "COMPLETED") {
        PrStatus::Running
    } else if checks
        .iter()
        .all(|(_, conclusion)| matches!(*conclusion, "SUCCESS" | "NEUTRAL" | "SKIPPED"))
    {
        PrStatus::Green
    } else {
        PrStatus::Red
    }
}

/// A pull request's red as the forge shows it: the head it was read at and the note that names
/// each failing job, its failed step and that step's output.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedRead {
    pub head: String,
    pub note: String,
}

/// One `spira/*` branch as git, the forge and the holders say it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Branch {
    pub br: String,
    pub tip: String,
    pub pr_state: PrState,
    pub merge_sha: Option<String>,
    pub holder_alive: bool,
    pub content_on_base: bool,
    /// An open pull request whose branch no longer contains the base: it is refreshed.
    pub behind: bool,
    /// The head the forge holds for the branch's open pull request, as a full object id; none is
    /// a head that could not be read, which is neither equal to the tip nor different from it.
    pub published: Option<String>,
    /// The pull request, read for a branch whose bead may be handed on.
    pub pr: Option<PrRead>,
    /// Why an open, current pull request reads red; read only for such a one.
    pub red: Option<RedRead>,
}

impl Branch {
    /// The bead the branch is named for.
    pub fn id(&self) -> &str {
        self.br.trim_start_matches("spira/")
    }
}

/// An open pull request from this installation's identity: its number and its head branch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPr {
    pub number: u64,
    pub br: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Repo {
    pub name: String,
    pub path: String,
    pub landref: String,
    pub base_fq: String,
    pub base_sha: String,
    pub branches: Vec<Branch>,
    /// The repository's open pull requests as the forge lists them.
    pub open_prs: Vec<OpenPr>,
    /// The listing could not be read: no branch is started on a guess that none is open.
    pub open_prs_unreadable: bool,
}

/// What the observe read outside the store.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub forge_enabled: bool,
    pub repos: Vec<Repo>,
}

impl Snapshot {
    /// The beads the branches name, by id.
    pub fn ids(&self) -> BTreeSet<String> {
        self.repos
            .iter()
            .flat_map(|r| r.branches.iter().map(|b| b.id().to_string()))
            .collect()
    }
}

/// What the observe is asked: the beads whose rows say their builder has not handed them on, whose
/// branches need no read of the pull request, the base or the holder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObserveIn {
    pub not_handed: BTreeSet<String>,
}

/// The per-branch machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Start,
    Rebasing,
    Confining,
    Pushing,
    PrOpen,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    PrMerged,
    PrClosedUnmerged,
    PrOpenOrNone,
    Conflict,
    RefreshCap,
    RebaseOk,
    Violation,
    Inconclusive,
    ConfineOk,
    PushOk,
    PrArmed,
}

pub static TABLE: &[(State, Trigger, State)] = &[
    (State::Start, Trigger::PrMerged, State::Done),
    (State::Start, Trigger::PrClosedUnmerged, State::Done),
    (State::Start, Trigger::PrOpenOrNone, State::Rebasing),
    (State::Rebasing, Trigger::Conflict, State::Done),
    (State::Rebasing, Trigger::RefreshCap, State::Done),
    (State::Rebasing, Trigger::RebaseOk, State::Confining),
    (State::Confining, Trigger::Violation, State::Done),
    (State::Confining, Trigger::Inconclusive, State::Done),
    (State::Confining, Trigger::ConfineOk, State::Pushing),
    (State::Pushing, Trigger::PushOk, State::PrOpen),
    (State::PrOpen, Trigger::PrArmed, State::Done),
];

pub fn step(state: State, event: Trigger) -> Result<State, String> {
    TABLE
        .iter()
        .find(|(s, e, _)| *s == state && *e == event)
        .map(|(_, _, to)| *to)
        .ok_or_else(|| format!("{NAME}: {event:?} is not legal in state {state:?}"))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchCarry {
    pub state: State,
    pub refreshes: u32,
    pub requeues: u32,
    /// The request its leg waited on ended with no answer: the next look starts the leg again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

/// The open pull request a branch with none of its own waits behind.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waits {
    pub number: u64,
    pub br: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub branches: BTreeMap<String, BranchCarry>,
    /// Bead id to its pull request, replaced each observe.
    pub prs: BTreeMap<String, PrRead>,
    /// Bead id to the open pull request of another branch it waits behind, replaced each observe.
    pub waits: BTreeMap<String, Waits>,
    /// The ids, comma-joined, whose rows and content the next turn's facts read; empty before the
    /// first turn names them.
    pub asking: String,
}

/// Everything a branch's steps need, carried in each request's input so its outcome can take the
/// next step without the snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leg {
    pub repo: String,
    pub path: String,
    pub landref: String,
    pub base_fq: String,
    pub base_sha: String,
    pub br: String,
    pub id: String,
    pub tip: String,
    pub pr_state: PrState,
    pub version: u64,
    /// The bead's title, for the pull request's.
    #[serde(default)]
    pub cause: String,
}

/// A rebase step's answer: `rebase-stale rebase-branch` exit 0 is `Ok`, exit 1 (a named failure)
/// is `Conflict`. Any other exit is the request failing: no verdict on the branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RebaseOutcome {
    Ok,
    Conflict { detail: String },
}

/// A confine step's answer: `confine.sh`'s exit status and its last line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfineOutcome {
    pub status: i32,
    pub detail: String,
}

fn act(effect: &str, key: String, leg: &Leg) -> Request {
    Request {
        name: effect.to_string(),
        key,
        input: serde_json::to_string(leg).unwrap_or_default(),
        deadline_ms: ACTS
            .iter()
            .find(|(n, _)| *n == effect)
            .map_or(0, |(_, d)| *d),
    }
}

fn rebase(leg: &Leg) -> Request {
    act(REBASE, format!("{}/{}", leg.br, leg.base_sha), leg)
}

/// A refresh or publish of an open pull request: keyed by the tip too, so a resubmit at a new
/// tip is not suppressed as a repeat of the earlier leg at the same base.
fn rebase_open(leg: &Leg) -> Request {
    act(
        REBASE,
        format!("{}/{}/{}", leg.br, leg.base_sha, leg.tip),
        leg,
    )
}

/// What one pass over the snapshot has decided so far.
struct Pass<'a> {
    carry: &'a Carry,
    next: Carry,
    acts: Vec<Request>,
    now_s: u64,
    refresh_max: u32,
}

impl Pass<'_> {
    /// The pass's step for a branch whose bead is handed on, in its repository and not superseded.
    fn pr_step(&mut self, r: &Repo, b: &Branch, leg: &Leg, c: &mut BranchCarry) {
        let id = &leg.id;
        match b.pr_state {
            PrState::Merged => {
                let sha = b.merge_sha.clone().unwrap_or_else(|| r.base_sha.clone());
                self.acts.push(merged(leg, &sha));
                c.state = State::Done;
            }
            PrState::Closed => c.state = State::Done,
            PrState::None if r.open_prs_unreadable => {}
            PrState::None => match r
                .open_prs
                .iter()
                .filter(|p| p.br != b.br)
                .min_by_key(|p| p.number)
            {
                Some(p) => {
                    let waits = Waits {
                        number: p.number,
                        br: p.br.clone(),
                    };
                    self.next.waits.insert(id.clone(), waits);
                }
                None => {
                    self.acts.push(rebase(leg));
                    c.state = State::Rebasing;
                }
            },
            PrState::Open if b.behind && c.refreshes >= self.refresh_max => {
                let subject = format!("{id}: {} refreshed {} times", b.br, c.refreshes);
                let ask = Leg {
                    cause: subject.clone(),
                    ..leg.clone()
                };
                self.acts.push(act(ASK, subject, &ask));
                c.state = State::Done;
            }
            PrState::Open if b.behind => {
                self.acts.push(rebase_open(leg));
                c.refreshes += 1;
                c.state = State::Rebasing;
            }
            PrState::Open if b.published.as_deref().is_some_and(|head| head != b.tip) => {
                self.acts.push(rebase_open(leg));
                c.state = State::Rebasing;
            }
            PrState::Open if b.red.as_ref().is_some_and(|red| red.head == b.tip) => {
                let note = b.red.as_ref().map_or("", |red| red.note.as_str());
                let cause = Leg {
                    cause: format!("pr-checks-red: {note}"),
                    ..leg.clone()
                };
                let key = format!("{id}/pr-checks-red/{}", b.tip);
                self.acts.push(act(REOPEN, key, &cause));
                c.state = State::Done;
            }
            PrState::Open => {}
        }
    }

    fn branch(&mut self, r: &Repo, b: &Branch, bead: &BeadRow) {
        if let Some(read) = b.pr.filter(|_| bead.handed_on) {
            let since = self
                .carry
                .prs
                .get(&bead.id)
                .filter(|k| k.number == read.number && k.status == read.status)
                .map_or(self.now_s, |k| k.since);
            self.next
                .prs
                .insert(bead.id.clone(), PrRead { since, ..read });
        }
        let leg = Leg {
            repo: r.name.clone(),
            path: r.path.clone(),
            landref: r.landref.clone(),
            base_fq: r.base_fq.clone(),
            base_sha: r.base_sha.clone(),
            br: b.br.clone(),
            id: bead.id.clone(),
            tip: b.tip.clone(),
            pr_state: b.pr_state,
            version: bead.version,
            cause: String::new(),
        };
        if !bead.handed_on {
            if b.pr_state == PrState::Merged {
                let sha = b.merge_sha.clone().unwrap_or_else(|| r.base_sha.clone());
                self.acts.push(merged(&leg, &sha));
            }
            return;
        }
        if bead.repo != r.name || bead.superseded {
            return;
        }
        if b.content_on_base {
            let key = format!("{}/{}", bead.id, bead.version);
            self.acts.push(act(DELIVER_BY_CONTENT, key, &leg));
            return;
        }
        if b.holder_alive {
            if let Some(c) = self.carry.branches.get(&b.br) {
                self.next.branches.insert(b.br.clone(), c.clone());
            }
            return;
        }
        let mut c = self.carry.branches.get(&b.br).cloned().unwrap_or_default();
        if !matches!(c.state, State::Start | State::Done) {
            if !c.stale {
                self.next.branches.insert(b.br.clone(), c);
                return;
            }
            c.state = State::Start;
            c.stale = false;
            if b.behind {
                c.refreshes = c.refreshes.saturating_sub(1);
            }
        }
        self.pr_step(r, b, &leg, &mut c);
        if c != BranchCarry::default() {
            self.next.branches.insert(b.br.clone(), c);
        }
    }
}

fn merged(leg: &Leg, sha: &str) -> Request {
    let at = Leg {
        tip: sha.to_string(),
        ..leg.clone()
    };
    act(DELIVER_PR_MERGED, format!("{}/{sha}", leg.id), &at)
}

/// The filter over every branch in (priority, closed_at) order, then the branch machine's first
/// step for each branch it starts. A branch mid-machine waits for its request's outcome
/// ([`on_outcome`]) unless that ended with no answer; a branch that left the snapshot leaves the
/// carry.
pub fn decide_with(
    carry: &Carry,
    snap: &Snapshot,
    beads: &BTreeMap<String, BeadRow>,
    now_s: u64,
    refresh_max: u32,
) -> (Carry, Vec<Request>) {
    if !snap.forge_enabled {
        return (carry.clone(), vec![]);
    }
    let mut pass = Pass {
        carry,
        next: Carry {
            asking: carry.asking.clone(),
            ..Carry::default()
        },
        acts: vec![],
        now_s,
        refresh_max,
    };
    for r in &snap.repos {
        let mut branches: Vec<&Branch> = r.branches.iter().collect();
        branches.sort_by_key(|b| {
            beads.get(b.id()).map_or((u8::MAX, u64::MAX), |x| {
                (x.priority, x.closed_at_ms.unwrap_or(u64::MAX))
            })
        });
        for b in branches {
            if let Some(bead) = beads.get(b.id()) {
                pass.branch(r, b, bead);
            }
        }
    }
    (pass.next, pass.acts)
}

/// How a request a branch's leg waited on ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended<'a> {
    Succeeded(&'a str),
    Failed,
    /// No answer will come and whether it ran is unknown.
    Unanswered,
}

/// A branch's next step on its current request's outcome: rebase, confine, force-push, the pull
/// request created (when absent) and armed, then done. A conflict, a violation or a refused push
/// ends the machine, a conflict and a violation sending the bead back to rework.
pub fn on_outcome(
    carry: &Carry,
    effect: &str,
    input: &str,
    ended: Ended<'_>,
) -> (Carry, Vec<Request>) {
    let mut next = carry.clone();
    let mut acts = vec![];
    let Ok(leg) = serde_json::from_str::<Leg>(input) else {
        return (next, acts);
    };
    let Some(c) = next.branches.get_mut(&leg.br) else {
        return (next, acts);
    };
    let ok = matches!(ended, Ended::Succeeded(_));
    let body = match ended {
        Ended::Succeeded(body) => body,
        _ => "",
    };
    if ended == Ended::Unanswered {
        let waited = matches!(
            (c.state, effect),
            (State::Rebasing, REBASE)
                | (State::Confining, CONFINE)
                | (State::Pushing, FORCE_PUSH)
                | (State::PrOpen, PR_CREATE | PR_AUTOMERGE)
        );
        c.stale |= waited;
        return (next, acts);
    }
    let trigger = match (c.state, effect, ok) {
        (State::Rebasing, REBASE, true) => match serde_json::from_str::<RebaseOutcome>(body) {
            Ok(RebaseOutcome::Ok) => Trigger::RebaseOk,
            Ok(RebaseOutcome::Conflict { .. }) => Trigger::Conflict,
            Err(_) => {
                c.state = State::Done;
                return (next, acts);
            }
        },
        (State::Rebasing, REBASE, false) => {
            c.state = State::Done;
            return (next, acts);
        }
        (State::Confining, CONFINE, true) => match serde_json::from_str::<ConfineOutcome>(body) {
            Ok(ConfineOutcome { status: 0, .. }) => Trigger::ConfineOk,
            Ok(ConfineOutcome { status: 2, .. }) => Trigger::Violation,
            _ => Trigger::Inconclusive,
        },
        (State::Confining, CONFINE, false) => Trigger::Inconclusive,
        (State::Pushing, FORCE_PUSH, true) => Trigger::PushOk,
        (State::Pushing, FORCE_PUSH, false) => {
            c.state = State::Done;
            return (next, acts);
        }
        (State::PrOpen, PR_CREATE, _) => {
            acts.push(act(PR_AUTOMERGE, format!("{}/{}", leg.repo, leg.br), &leg));
            return (next, acts);
        }
        (State::PrOpen, PR_AUTOMERGE, _) => Trigger::PrArmed,
        _ => return (next, acts),
    };
    let Ok(to) = step(c.state, trigger) else {
        return (next, acts);
    };
    match trigger {
        Trigger::RebaseOk => acts.push(act(CONFINE, format!("{}/{}", leg.id, leg.tip), &leg)),
        Trigger::Conflict => {
            let detail = match serde_json::from_str::<RebaseOutcome>(body) {
                Ok(RebaseOutcome::Conflict { detail }) => detail,
                _ => String::new(),
            };
            acts.push(act(
                REOPEN,
                format!("{}/rebase-conflict", leg.id),
                &Leg {
                    cause: format!("rebase-conflict: conflict: {detail}"),
                    ..leg.clone()
                },
            ))
        }
        Trigger::Violation => {
            let detail = serde_json::from_str::<ConfineOutcome>(body)
                .map(|o| o.detail)
                .unwrap_or_default();
            acts.push(act(
                REOPEN,
                format!("{}/confine-violation", leg.id),
                &Leg {
                    cause: format!("confine-violation: 2 {detail}"),
                    ..leg.clone()
                },
            ))
        }
        Trigger::ConfineOk => acts.push(act(FORCE_PUSH, format!("{}/{}", leg.br, leg.tip), &leg)),
        Trigger::PushOk if leg.pr_state == PrState::None => {
            acts.push(act(PR_CREATE, format!("{}/{}", leg.repo, leg.br), &leg))
        }
        Trigger::PushOk => acts.push(act(PR_AUTOMERGE, format!("{}/{}", leg.repo, leg.br), &leg)),
        _ => {}
    }
    c.state = to;
    (next, acts)
}

/// The states a lifecycle row names for beads whose builder has handed them on: everything but
/// READY, WORKING and REWORK, which includes the ones that are over.
pub fn handed_on(state: &str) -> bool {
    state != "-" && !state.is_empty() && !matches!(state, "READY" | "WORKING" | "REWORK")
}

fn array(printed: &str) -> Result<Vec<serde_json::Value>, String> {
    let at = printed.find(['[', '{']).unwrap_or(printed.len());
    match serde_json::from_str::<serde_json::Value>(&printed[at..]) {
        Ok(serde_json::Value::Array(a)) => Ok(a),
        Ok(o @ serde_json::Value::Object(_)) => Ok(vec![o]),
        _ => Err(format!("not a list: {printed:?}")),
    }
}

/// Bead id to lifecycle state among the rows a `list --ids` printed.
pub fn states_of(printed: &str) -> Result<BTreeMap<String, String>, String> {
    Ok(array(printed)
        .map_err(|e| format!("{ROWS}: {e}"))?
        .iter()
        .filter_map(|r| {
            Some((
                r["bead_id"].as_str()?.to_string(),
                r["state"].as_str()?.to_string(),
            ))
        })
        .collect())
}

/// The beads of the content `content list` printed, each with the state its lifecycle row says;
/// a bead with no row has state `-`. A bead without a `repo:` label belongs to `home_repo`.
pub fn beads_of(
    printed: &str,
    states: &BTreeMap<String, String>,
    home_repo: &str,
) -> Result<BTreeMap<String, BeadRow>, String> {
    let items = array(printed).map_err(|e| format!("{CONTENT}: {e}"))?;
    Ok(items
        .iter()
        .filter_map(|v| {
            let id = v["id"].as_str().filter(|i| !i.is_empty())?.to_string();
            let repo = v["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str()?.strip_prefix("repo:"))
                .next()
                .unwrap_or(home_repo)
                .to_string();
            let superseded = v["dependencies"].as_array().is_some_and(|deps| {
                deps.iter().any(|d| {
                    d["dependency_type"].as_str().or(d["type"].as_str()) == Some("supersedes")
                })
            });
            let state = states.get(&id).map_or("-", String::as_str);
            let priority = v["priority"]
                .as_i64()
                .unwrap_or(2)
                .clamp(0, i64::from(u8::MAX)) as u8;
            Some((
                id.clone(),
                BeadRow {
                    id,
                    repo,
                    handed_on: handed_on(state),
                    superseded,
                    priority,
                    closed_at_ms: None,
                    version: 0,
                },
            ))
        })
        .collect())
}

/// What the decider reads of its config.
pub struct Config {
    pub refresh_max: u32,
    pub home_repo: String,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let ids = |head: &[&str], tail: &[&str]| -> Vec<Arg> {
            head.iter()
                .map(|w| Arg::text(w))
                .chain([Arg::carried("/asking", NO_IDS)]) // not a path: a JSON pointer into the carry
                .chain(tail.iter().map(|w| Arg::text(w)))
                .collect()
        };
        Decide {
            asks: vec![
                Ask::read(ROWS, ids(&["list", "--ids"], &[])),
                Ask::read(
                    CONTENT,
                    ids(
                        &["content", "list", "--all", "--limit", "0", "--json", "--id"],
                        &[],
                    ),
                ),
            ],
        }
    }
}

fn probe(input: &ObserveIn) -> Effect {
    Effect::Probe(Request {
        name: OBSERVE.to_string(),
        key: OBSERVE.to_string(),
        input: serde_json::to_string(input).unwrap_or_default(),
        deadline_ms: OBSERVE_DEADLINE_MS,
    })
}

fn joined(ids: &BTreeSet<String>) -> String {
    if ids.is_empty() {
        return NO_IDS.to_string();
    }
    ids.iter().cloned().collect::<Vec<_>>().join(",")
}

impl Decide {
    /// The beads whose rows, as far as the facts have them, say they are not handed on.
    fn not_handed(input: &Input<'_, Carry, Config>) -> ObserveIn {
        let states = input
            .facts
            .ok()
            .and_then(|f| f.read(ROWS).ok())
            .and_then(|printed| states_of(printed).ok())
            .unwrap_or_default();
        ObserveIn {
            not_handed: states
                .into_iter()
                .filter(|(_, state)| !handed_on(state))
                .map(|(id, _)| id)
                .collect(),
        }
    }

    fn asked(&self, input: &Input<'_, Carry, Config>, base: &Carry) -> Decision<Carry> {
        Decision {
            effects: vec![probe(&Self::not_handed(input))],
            carry: base.clone(),
            next_wake_ms: None,
        }
    }

    fn observed(
        &self,
        input: &Input<'_, Carry, Config>,
        base: &Carry,
        body: &str,
    ) -> Decision<Carry> {
        let unchanged = || Decision {
            effects: vec![],
            carry: base.clone(),
            next_wake_ms: None,
        };
        let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
            return unchanged();
        };
        if !snap.forge_enabled {
            return unchanged();
        }
        let retry = Some(input.now_ms + CADENCE_MS);
        let Ok(facts) = input.facts else {
            return Decision {
                next_wake_ms: retry,
                ..unchanged()
            };
        };
        let want = snap.ids();
        let have: BTreeSet<&str> = base.asking.split(',').collect();
        if !want.iter().all(|id| have.contains(id.as_str())) {
            let next = Carry {
                asking: joined(&want),
                ..base.clone()
            };
            return Decision {
                effects: vec![probe(&Self::not_handed(input)), Effect::CarryUnjournaled],
                carry: next,
                next_wake_ms: None,
            };
        }
        let read = facts
            .read(ROWS)
            .and_then(states_of)
            .and_then(|states| beads_of(facts.read(CONTENT)?, &states, &input.config.home_repo));
        let Ok(beads) = read else {
            return Decision {
                next_wake_ms: retry,
                ..unchanged()
            };
        };
        let (carry, acts) = decide_with(
            base,
            &snap,
            &beads,
            input.now_ms / 1000,
            input.config.refresh_max,
        );
        Decision {
            effects: acts.into_iter().map(Effect::Request).collect(),
            carry,
            next_wake_ms: None,
        }
    }

    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        base: &Carry,
        asked: &Asked,
        outcome: &Outcome,
    ) -> Decision<Carry> {
        let retry = |ms: Option<u64>| Decision {
            effects: vec![],
            carry: base.clone(),
            next_wake_ms: ms,
        };
        if asked.name == OBSERVE {
            return match outcome {
                Outcome::Succeeded(body) => self.observed(input, base, body),
                Outcome::Failed(_)
                | Outcome::TimedOut {
                    lost_at_restart: false,
                } => retry(Some(input.now_ms + CADENCE_MS)),
                Outcome::TimedOut {
                    lost_at_restart: true,
                }
                | Outcome::Shadowed => retry(None),
            };
        }
        let ended = match outcome {
            Outcome::Succeeded(body) => Ended::Succeeded(body),
            Outcome::Failed(_)
            | Outcome::TimedOut {
                lost_at_restart: false,
            } => Ended::Failed,
            Outcome::TimedOut {
                lost_at_restart: true,
            }
            | Outcome::Shadowed => Ended::Unanswered,
        };
        let (carry, acts) = on_outcome(base, &asked.name, &asked.input, ended);
        Decision {
            effects: acts.into_iter().map(Effect::Request).collect(),
            carry,
            next_wake_ms: (ended == Ended::Failed).then_some(input.now_ms + CADENCE_MS),
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[
        Row::Map("branches"),
        Row::Map("prs"),
        Row::Map("waits"),
        Row::Field("asking"),
    ];
    const WATCHES: &'static [Watch] = &[Watch::RepoMap];
    const TOPICS: &'static [&'static str] = &["ref/#"];
    const FORGE: &'static [ForgeKind] = &[ForgeKind::PullRequest, ForgeKind::Check];
    const HEARS: &'static [&'static str] = &[LAND_WANTED];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            refresh_max: values
                .get(PR_REFRESH_MAX_KEY)?
                .trim()
                .parse()
                .unwrap_or(PR_REFRESH_MAX),
            home_repo: values.get(HOME_REPO_KEY)?.to_string(),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let base = Carry {
            asking: if input.carried.asking.is_empty() {
                NO_IDS.to_string()
            } else {
                input.carried.asking.clone()
            },
            ..input.carried.clone()
        };
        let mut decision = match input.event {
            Event::Woke => self.asked(input, &base),
            Event::Heard { tag, .. } if tag == LAND_WANTED => self.asked(input, &base),
            Event::Heard { .. } => Decision {
                effects: vec![],
                carry: base.clone(),
                next_wake_ms: None,
            },
            Event::Answered { asked, outcome } => self.answered(input, &base, asked, outcome),
        };
        let only_asking = Carry {
            asking: base.asking.clone(),
            ..decision.carry.clone()
        } == base;
        if decision.carry != *input.carried
            && only_asking
            && !decision.effects.contains(&Effect::CarryUnjournaled)
        {
            decision.effects.push(Effect::CarryUnjournaled);
        }
        decision
    }
}

#[cfg(test)]
mod tests;
