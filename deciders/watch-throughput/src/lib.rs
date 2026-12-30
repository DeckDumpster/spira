//! # watch.throughput — the landing stall
//!
//! Every minute, per registered repo: an unheld bead SUBMITTED, CERTIFIED or IN_DELIVERY there that
//! has waited `SPIRA_THROUGHPUT_STALL_SECS` with nothing landing (counted from the latest of its
//! entering that state, its last hold being lifted and the last landing) is a stall, named by its oldest bead. A stall raises one express P0 incident
//! (hourly landings, the repo's rounds, the last landing), held as an alarm; the stall is held on
//! its topic whether or not that filing succeeded, so the Concierge is told once per episode. The episode is cleared by the
//! next landing; a bead parked IN_DELIVERY as `delivered-certifies-nothing` is deliberate and never waiting; a stall older than the 24 h landing window is one episode. A low trailing-day rate alone triggers nothing, and nothing here halts the world.
//!
//! A stall whose every waiting bead is held back by a prerequisite (its row's `blocked_by`, or the
//! batcher's refusal) that is itself WORKING, SUBMITTED, CERTIFIED or IN_DELIVERY is a dependency
//! wait: no incident, one report per episode, and the row's `waiting_on`. The rule is
//! [`dependency`]; a waiting bead with no live blocker
//! (an idle prerequisite, or none) files as any stall, naming the oldest bead's prerequisite.
//!
//! An open round that has progressed within the stall bound holds the page back: its store row,
//! the phase, step, test counts or build log its pass records there, a land step or certify leg it
//! has not been in, a mender picking up, committing or checking its red, or (a forge batch) its CI
//! run's last activity. A forge batch whose CI run is queued or running is waiting, not quiet, until
//! that run passes its time limit. A round whose mender is inside its deadline is never stalled, and one
//! waiting for the host round slot progresses with the rounds that are not.
//! A round quiet that long pages and names where it stands. A repo that cuts no rounds (pr, push)
//! has nothing to hold it. A reserved bead, and a repo whose `rounds` or `land` lane is stopped,
//! are not waiting.
//!
//! One per-repo condition pages and stops nothing: a round that passed and
//! has not landed within `SPIRA_THROUGHPUT_PASSED_GRACE` seconds, or at once, halt grace or no,
//! when a batcher's carry records that its land was refused; it then carries the refusal's line. Round record files naming a round
//! the store has ended, or never held, are removed each tick (`CLEAR`); a file naming a round the
//! store holds open, or cannot answer for, is refused clearing and held by name. A bare
//! `forge-state` file (`pending`, naming no round) is live while the store holds an open batch for
//! its repo, and refused and held by name when it holds none or cannot say.
//!
//! A waiting bead's entry time is the `since` column of its lifecycle row, as `spira-lc list
//! --state WORKING,SUBMITTED,CERTIFIED,IN_DELIVERY` (its WORKING rows are only blockers' states) prints it (a string of digits); the bead machine stamps
//! it on every state change. A null `since` is a P2 data defect, held per repo while it lasts.
//!
//! A row with any hold is a deliberate state no batcher can cut: it is not waiting (not counted,
//! named or judged for a null `since`), and counts only as a `held` prerequisite. Lifting a hold
//! restamps no `since`, and the row keeps no release time, so it is read from `spira-lc history`
//! (the newest applied `Unhold`, `Reply` or `AskWithdrawn`), only for a bead that would otherwise
//! stall its repo.
//!
//! A landing is a commit naming a bead on a repo's landing ref (resolved as `spira_landref` does,
//! never the lane name): the ref is the authority on what landed. A count that cannot be read
//! files nothing, and holds BLIND once it has stayed unreadable past `SPIRA_THROUGHPUT_STALL_SECS`, until the next good read. A store read that fails inside an activation's restart window
//! (`SPIRA_ACTIVATION_STORE_BOUND`) says nothing; if the store is still unreadable on a later pass past that bound, BLIND is held at once, naming the activation and the bound. A git
//! failure is never put down to the restart. A git ref read is retried once in the same pass; store reads are not.
//!
//! A filed stall episode, an undated waiting bead and an
//! unlanded passed round are held on `watch/throughput/<repo>`, BLIND and a refused record on
//! `watch/throughput/all`, each in the words it was first held with. Conditions past the stored
//! row's bound are counted (`and N more`), not named. A dependency wait is a report on
//! `watch/throughput/event`, not a condition.
//!
//! It does no input or output: the observe and the clear are `worker-git`'s, the filing and the
//! close `worker-surfaces`'s. The batchers' refusals arrive as their carries, and the live rows, the
//! idle prerequisites' rows and the day's rounds as declared reads. The prerequisites are read by
//! the ids the last turn carried: until that read covers every idle prerequisite the turn carries
//! them and asks the observe again, and no wait is judged on a state not read. A bead that would stall
//! its repo has its hold releases read by the observe, asked for by name the same way.

use std::collections::{BTreeMap, BTreeSet};

use conditions::{resend, settle, Change, Published, Standing};
use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Row, Values,
    PUBLISH,
};
use serde::{Deserialize, Serialize};
pub use watcher_pure::activation::{restart_overrun, Activation};
use watcher_pure::iso8601::stamp;

pub use watcher_pure::dependency;

use batcher_pure::landing::LandProgress;
use lifecycle::mending::MendingRow;

use crate::batcher_local::{LandAttempt, LandVerdict};

pub mod rows;

pub const NAME: &str = "watch.throughput";
pub const STREAM: &str = "watch.throughput";
pub const TICK: &str = "watch.throughput.tick";
pub const STATE: &str = "watch.throughput.state";
pub const HEARD: &str = "watch.throughput.heard";
pub const OBSERVE: &str = "watch.throughput.observe";
pub const FILE: &str = "watch.throughput.file";
pub const CLEAR: &str = "watch.throughput.clear";
pub const CLOSE: &str = "watch.throughput.close";
/// The declared reads: the live rows, the rows of the idle prerequisites the last turn carried, and the day's rounds.
pub const LIVE_ROWS: &str = "live";
pub const PREREQUISITES: &str = "prerequisites";
pub const ROUNDS: &str = "rounds";
/// Stands for no id until the carry holds the prerequisites to read.
pub const NO_IDS: &str = "none";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE, CLEAR, CLOSE, PUBLISH];
pub const KEYS: &[&str] = &[
    "SPIRA_THROUGHPUT_STALL_SECS",
    "SPIRA_THROUGHPUT_PASSED_GRACE",
    "SPIRA_ACTIVATION_STORE_BOUND",
    "SPIRA_ID_PREFIX",
];
/// The span of the rounds read: the day, in seconds.
const ROUNDS_WINDOW_S: &str = "86400";
/// The least time between two looks.
pub const CADENCE_MS: u64 = 60_000;
pub const DEADLINE_MS: u64 = 60_000;
const FILE_DEADLINE_MS: u64 = 120_000;
const TAG: &str = "throughput";
/// The batchers whose carries name the pool members each refused for an unlanded prerequisite.
pub const BATCHERS: [&str; 2] = ["batcher.local", "batcher.forge"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub stall_s: u64,
    pub passed_grace_s: u64,
    pub activation_bound_s: u64,
}

/// The world's work-plane halt, a declared state: a condition of "nothing is cutting or
/// landing" is held by it rather than paged.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Halt {
    pub since: u64,
    pub why: String,
}

impl Halt {
    pub fn held_text(&self, now: u64) -> String {
        format!(
            "held by world halt since {} ({}s), why: {}",
            stamp(self.since),
            now.saturating_sub(self.since),
            self.why
        )
    }
}

/// A store maintenance whose hold is on, and whether the process that owns it is still alive.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Maintenance {
    pub owner: String,
    pub why: String,
    pub since: u64,
    pub pid: u32,
    #[serde(default)]
    pub owner_alive: bool,
}

/// The one page for a maintenance whose owning process is gone with the hold still on.
pub fn maintenance_orphaned(m: &Maintenance) -> String {
    watcher_pure::activation::maintenance_orphaned(&m.owner, m.since, m.pid)
}

fn request(name: &str, key: String, input: String, deadline_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key,
        input,
        deadline_ms,
    })
}

/// The publish that takes the broker to `held`, moving `published` on.
fn stand(row: &str, published: &mut Published, held: &[Standing], now_ms: u64) -> Option<Effect> {
    let (next, change) = settle(row, published, conditions::lines(held), now_ms);
    *published = next;
    change.map(Effect::Publish)
}

/// One repo's rounds over the day.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRounds {
    pub repo: String,
    pub cut: u64,
    pub abandoned: u64,
    pub landed: u64,
}

/// A round that passed CI and has not reached a landed state, and how long it has sat there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unlanded {
    pub repo: String,
    pub batch: String,
    pub state: String,
    /// The head the store holds the round at.
    #[serde(default)]
    pub head: String,
    pub age_s: u64,
    /// The line `queue round land` refused it with, from the batcher's carry.
    #[serde(default)]
    pub refusal: Option<String>,
    /// The land effect's own record on the round, when it has made one.
    #[serde(default)]
    pub landing: Option<LandProgress>,
}

impl Unlanded {
    /// The land effect is running or waiting and has reported within its own deadline.
    fn landing_moves(&self, now: u64) -> bool {
        self.landing.as_ref().is_some_and(|l| l.moving(now))
    }
}

/// What the queue's round record files stand at: the paths nothing live names, and the files
/// refused clearing, each with its reason.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Records {
    pub clear: Vec<String>,
    pub held: Vec<String>,
}

/// One repo's landings over the day: beads per hour (oldest first), the time of the last, and
/// the beads waiting to land.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoLanding {
    pub repo: String,
    pub hourly: Vec<u64>,
    /// Epoch seconds of the last landing inside the day; 0 when the day holds none.
    pub last_landing: u64,
    /// Unheld beads SUBMITTED, CERTIFIED or IN_DELIVERY for this repo.
    pub waiting: u64,
    /// The waiting bead that entered its state first.
    #[serde(default)]
    pub oldest: Option<Waiting>,
    /// A waiting bead whose lifecycle row has a null `since`.
    #[serde(default)]
    pub undated: Option<String>,
    /// The waiting bead ids.
    #[serde(default)]
    pub beads: Vec<String>,
    /// The newest commit on the landing ref that names a bead.
    #[serde(default)]
    pub last: Option<LastLanding>,
}

/// The landing a stall episode ends on, as the landing ref reads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastLanding {
    pub commit: String,
    pub bead: String,
    pub landref: String,
    pub at: u64,
}

/// A bead waiting to land, and the epoch second it entered its current state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub bead: String,
    #[serde(default)]
    pub since: Option<u64>,
}

pub fn waited_s(l: &RepoLanding, now_ms: u64) -> Option<u64> {
    l.oldest
        .as_ref()
        .and_then(|o| o.since)
        .map(|since| (now_ms / 1000).saturating_sub(since.max(l.last_landing)))
}

fn undated(l: &RepoLanding) -> bool {
    l.undated.is_some()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub readable: bool,
    pub landings: Vec<RepoLanding>,
    pub repos: Vec<RepoRounds>,
    pub unlanded: Vec<Unlanded>,
    pub records: Records,
    #[serde(default)]
    pub halt: Option<Halt>,
    /// The newest release activation, epoch seconds.
    #[serde(default)]
    pub activated_at: Option<u64>,
    /// The activation whose store restart may still be under way.
    #[serde(default)]
    pub activation: Option<Activation>,
    /// A store maintenance whose hold is on.
    #[serde(default)]
    pub maintenance: Option<Maintenance>,
    /// Epoch seconds of the oldest round of the day: when it leaves the window a count moves.
    #[serde(default)]
    pub oldest_round: Option<u64>,
    /// The refusal the failing read returned; empty when the snapshot is readable.
    #[serde(default)]
    pub why: String,
    /// The refusal came from a lifecycle-store read.
    #[serde(default)]
    pub store_down: bool,
    /// `dependency::prerequisite_state` of every bead in a live state (`dependency::LIVE`), in any
    /// repo, and of every other prerequisite a waiting row names.
    #[serde(default)]
    pub states: BTreeMap<String, String>,
    /// Bead → its first unlanded prerequisite: the lifecycle row's `blocked_by`, under the batchers' refusals.
    #[serde(default)]
    pub blocked: BTreeMap<String, String>,
    /// Bead → when its newest hold was lifted, as its `history` reads, for each bead the observe was asked for.
    #[serde(default)]
    pub released: BTreeMap<String, Option<u64>>,
    /// The beads under a reservation.
    #[serde(default)]
    pub reserved: BTreeSet<String>,
    /// The repos whose `rounds` or `land` lane is stopped.
    #[serde(default)]
    pub stopped: BTreeSet<String>,
    /// Forge batch → its CI run, for each batch the observe was asked for; none when unread.
    #[serde(default)]
    pub runs: BTreeMap<String, Option<CiRun>>,
    /// The store's live mending rows.
    #[serde(default)]
    pub mendings: Vec<MendingRow>,
    /// The batches whose pass is waiting for the host round slot.
    #[serde(default)]
    pub slot_waiting: BTreeSet<String>,
    /// The open rounds, from the declared reads.
    #[serde(default)]
    pub rounds: Vec<Round>,
}

/// An open round as one look found it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Round {
    pub repo: String,
    pub batch: String,
    /// Where it stands, for the page.
    pub phase: String,
    /// Differs from the last look's when the round has progressed.
    pub mark: String,
    /// The land step, certify leg and repair steps it is at; one it has not been at before is
    /// progress, a retried one is not.
    #[serde(default)]
    pub steps: Vec<String>,
    /// The latest deadline of the menders working on it that have not passed theirs.
    #[serde(default)]
    pub mending_until: Option<u64>,
    #[serde(default)]
    pub slot_waiting: bool,
    /// Epoch seconds of activity the round's source dates itself.
    #[serde(default)]
    pub active: Option<u64>,
    /// Its CI run's [`CiRun::due`].
    #[serde(default)]
    pub ci_due: Option<u64>,
}

/// A forge batch's CI run as the observe read it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiRun {
    #[serde(default)]
    pub last_activity: Option<u64>,
    /// While the run is queued or running: the epoch second it passes its time limit.
    #[serde(default)]
    pub due: Option<u64>,
}

/// The newest progress of a repo's rounds since its landing at `landing`: a round cut in its
/// place starts from it, so rounds replaced without advancing do not hold the page back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progressed {
    pub landing: u64,
    pub at: u64,
}

/// A round's last mark, and the epoch second it last progressed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub mark: String,
    pub at: u64,
    #[serde(default)]
    pub steps: BTreeSet<String>,
    #[serde(default)]
    pub mending_until: Option<u64>,
}

/// A forge batch whose CI run the observe is to read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAsk {
    pub batch: String,
    pub repo: String,
    pub branch: String,
}

/// What `watch.throughput.file` is handed: one stall episode and the incident that names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub repo: String,
    pub last_landing: u64,
    pub title: String,
    pub body: String,
    pub line: String,
}

impl Filing {
    /// The incident's dedup reference: one per repo and stall episode, an episode being the
    /// stretch since one landing.
    pub fn reference(&self) -> String {
        Self::episode_reference(&self.repo, self.last_landing)
    }

    fn episode_reference(repo: &str, last_landing: u64) -> String {
        format!("incident:throughput-stall:{repo}:{last_landing}")
    }
}

/// An episode's incident to close: its reference, and the reading that ended the episode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closing {
    pub reference: String,
    pub evidence: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// BLIND is held and there has been no good read since.
    pub blind: bool,
    /// When the landings first went unreadable; none while they read.
    pub blind_since_ms: Option<u64>,
    /// The activation whose restart the store was last seen down for; none once a read is good.
    pub restarting: Option<Activation>,
    /// Repo → the last landing of the stall episode already filed.
    pub stalled: BTreeMap<String, u64>,
    /// Reference → an ended episode's close, until the store has taken it.
    pub closing: BTreeMap<String, Closing>,
    /// What holds the stall conditions while the work plane is halted; empty when it is not.
    pub halted: String,
    /// The last time a halt was seen: no wait counts from before it.
    pub resumed_at: u64,
    /// Open batch → its last progress.
    pub rounds: BTreeMap<String, Seen>,
    /// Repo → where a replacement round's credit starts.
    pub progressed: BTreeMap<String, Progressed>,
    /// Repo → the clause of the dependency wait its stall is excused by.
    pub waiting_on: BTreeMap<String, String>,
    /// The conditions standing, in line order, and what is held on the broker for them.
    pub conditions: Vec<Standing>,
    pub published: Published,
    /// The idle prerequisites the next turn's rows read asks the store for, comma-joined; [`NO_IDS`] for none.
    pub asking: String,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            blind: false,
            blind_since_ms: None,
            restarting: None,
            stalled: BTreeMap::new(),
            closing: BTreeMap::new(),
            halted: String::new(),
            resumed_at: 0,
            rounds: BTreeMap::new(),
            progressed: BTreeMap::new(),
            waiting_on: BTreeMap::new(),
            conditions: vec![],
            published: Published::default(),
            asking: NO_IDS.to_string(),
        }
    }
}

/// The first moment after `now_ms` at which something this snapshot is waiting on lapses: a landing's stall, the blind bound, a passed round's grace, the halt grace, a round leaving the day window, an activation window.
pub fn due(carry: &Carry, snap: &Snapshot, now_ms: u64, cfg: &Config) -> Option<u64> {
    let now = now_ms / 1000;
    let mut at: Vec<u64> = vec![];
    if snap.halt.is_some() {
        return None;
    }
    if !snap.readable {
        at.extend(
            snap.activation
                .as_ref()
                .filter(|_| snap.store_down && snap.maintenance.is_none())
                .map(|a| a.since + cfg.activation_bound_s + 1),
        );
        return at
            .into_iter()
            .map(|t| t * 1000)
            .chain(
                carry
                    .blind_since_ms
                    .filter(|_| !carry.blind && snap.maintenance.is_none())
                    .map(|since| since + cfg.stall_s * 1000 + 1),
            )
            .filter(|t| *t > now_ms)
            .min();
    }
    at.extend(
        snap.landings
            .iter()
            .filter_map(|l| Some(l.oldest.as_ref()?.since?.max(l.last_landing) + cfg.stall_s)),
    );
    if carry.resumed_at > 0 {
        let stalled = snap.landings.iter().any(|l| is_stalled(l, now_ms, cfg));
        at.extend(stalled.then_some(carry.resumed_at + cfg.stall_s));
        at.extend(
            snap.unlanded
                .iter()
                .any(|u| u.age_s >= cfg.passed_grace_s)
                .then_some(carry.resumed_at + cfg.passed_grace_s),
        );
    }
    at.extend(snap.unlanded.iter().map(|u| {
        let grace = now.saturating_sub(u.age_s) + cfg.passed_grace_s;
        match u.landing.as_ref().filter(|l| l.moving(now)) {
            Some(l) => grace.max(l.at + l.due_s + 1),
            None => grace,
        }
    }));
    at.extend(snap.oldest_round.map(|t| t + 24 * 3600 + 1));
    at.extend(carry.rounds.values().map(|s| s.at + cfg.stall_s));
    at.extend(carry.rounds.values().filter_map(|s| s.mending_until));
    // A run that ends wakes nothing, so one still waited on is looked at again within the bound.
    at.extend(
        snap.rounds
            .iter()
            .filter_map(|r| r.ci_due.filter(|due| *due > now))
            .map(|due| due.min(now + cfg.stall_s)),
    );
    at.into_iter()
        .map(|t| t * 1000)
        .filter(|t| *t > now_ms)
        .min()
}

pub struct Verdict {
    pub carry: Carry,
    pub acts: Vec<Effect>,
}

fn report(now_ms: u64, line: &str) -> Effect {
    Effect::Publish(conditions::report(TAG, line, now_ms))
}

/// Dates each open round's last progress.
fn follow_rounds(next: &mut Carry, carry: &Carry, snap: &Snapshot, now: u64) {
    next.rounds.clear();
    next.progressed = BTreeMap::new();
    for l in snap.landings.iter().filter(|l| l.oldest.is_some()) {
        let kept = carry.progressed.get(&l.repo);
        if let Some(p) = kept.filter(|p| p.landing == l.last_landing) {
            next.progressed.insert(l.repo.clone(), p.clone());
        }
    }
    for r in &snap.rounds {
        let was = carry.rounds.get(&r.batch);
        let mut steps = was.map(|s| s.steps.clone()).unwrap_or_default();
        let mut new_step = false;
        for s in &r.steps {
            new_step |= steps.insert(s.clone());
        }
        // A repair that ended before its deadline is progress; one that ran out is not.
        let repaired = r.mending_until.is_none()
            && was.is_some_and(|s| s.mending_until.is_some_and(|d| now < d));
        let at = match was {
            Some(s) if s.mark == r.mark && !new_step && !repaired => s.at,
            Some(_) => now,
            None => next.progressed.get(&r.repo).map_or(now, |p| p.at),
        };
        let at = at.max(r.active.unwrap_or(0).min(now));
        let mark = r.mark.clone();
        let mending_until = r.mending_until;
        next.rounds.insert(
            r.batch.clone(),
            Seen {
                mark,
                at,
                steps,
                mending_until,
            },
        );
    }
    let holder = snap
        .rounds
        .iter()
        .filter(|r| !r.slot_waiting)
        .filter_map(|r| next.rounds.get(&r.batch).map(|s| s.at))
        .max();
    for r in snap.rounds.iter().filter(|r| r.slot_waiting) {
        if let Some((seen, at)) = next.rounds.get_mut(&r.batch).zip(holder) {
            seen.at = seen.at.max(at);
        }
    }
    for l in snap.landings.iter().filter(|l| l.oldest.is_some()) {
        let newest = snap
            .rounds
            .iter()
            .filter(|r| r.repo == l.repo)
            .filter_map(|r| next.rounds.get(&r.batch).map(|s| s.at))
            .max();
        if let Some(at) = newest {
            let landing = l.last_landing;
            next.progressed
                .insert(l.repo.clone(), Progressed { landing, at });
        }
    }
}

/// `l`'s open round that progressed most recently, and how many seconds ago.
fn freshest<'a>(
    l: &RepoLanding,
    snap: &'a Snapshot,
    seen: &BTreeMap<String, Seen>,
    now_ms: u64,
) -> Option<(&'a Round, u64)> {
    snap.rounds
        .iter()
        .filter(|r| r.repo == l.repo)
        .filter_map(|r| {
            let at = seen.get(&r.batch)?.at;
            Some((r, (now_ms / 1000).saturating_sub(at)))
        })
        .min_by_key(|(_, quiet)| *quiet)
}

fn stall_filing(
    l: &RepoLanding,
    snap: &Snapshot,
    seen: &BTreeMap<String, Seen>,
    now_ms: u64,
    cfg: &Config,
) -> Filing {
    let stuck = freshest(l, snap, seen, now_ms).map_or(String::new(), |(r, quiet)| {
        format!(
            "round {} stuck in {}, no progress for {quiet}s",
            r.batch, r.phase
        )
    });
    let also = |sep: &str| {
        if stuck.is_empty() {
            String::new()
        } else {
            format!("{sep}{stuck}")
        }
    };
    let rounds = snap.repos.iter().find(|r| r.repo == l.repo);
    let hourly: Vec<String> = l.hourly.iter().map(u64::to_string).collect();
    let since = if l.last_landing == 0 {
        "no landing in the last 24h".to_string()
    } else {
        format!(
            "last landing {} ({}s ago)",
            stamp(l.last_landing),
            (now_ms / 1000).saturating_sub(l.last_landing)
        )
    };
    let rounds = rounds.map_or("none".to_string(), |r| {
        format!(
            "cut {} abandoned {} landed {}",
            r.cut, r.abandoned, r.landed
        )
    });
    let oldest = l.oldest.as_ref().map_or(String::new(), |o| {
        let held =
            dependency::blocker_of(&o.bead, &snap.blocked, &|id| snap.states.get(id).cloned())
                .map_or(String::new(), |(dep, state)| {
                    format!(", {}", dependency::blocked_by_text(&dep, state.as_deref()))
                });
        format!(
            "oldest {} waiting {}s{held}",
            o.bead,
            waited_s(l, now_ms).unwrap_or(0)
        )
    });
    let title = format!(
        "landing stalled on {}: {} beads waiting, {oldest}{}",
        l.repo,
        l.waiting,
        also("; ")
    );
    let body = format!("## Problem\nNo bead has landed on {} for at least {}s while {} sit unheld in SUBMITTED, CERTIFIED or IN_DELIVERY there.\n\n## Evidence\n- {oldest}{}\n- {since}\n- landings per hour over 24h, oldest first: {}\n- rounds over 24h: {rounds}\n\n## Ask\nRoot-cause why landing stopped and repair it. Nothing was halted.\n", l.repo, cfg.stall_s, l.waiting, also("\n- "), hourly.join(" "));
    let line = format!("P0 {}: landing stalled — {} beads waiting, {oldest}, {since}{}; raised as an alarm", l.repo, l.waiting, also(", "));
    Filing {
        repo: l.repo.clone(),
        last_landing: l.last_landing,
        title,
        body,
        line,
    }
}

fn cleared(repo: &str, episode: u64, l: Option<&RepoLanding>) -> Closing {
    let landed = l.is_some_and(|l| l.last_landing != episode);
    let reading = match l.and_then(|l| l.last.as_ref()) {
        Some(g) if landed => format!(
            "landing {} naming {} on {} at {}",
            g.commit,
            g.bead,
            g.landref,
            stamp(g.at)
        ),
        _ => "no landing ended it: the waiting beads are gone, held, reserved or stopped".to_string(),
    };
    Closing {
        reference: Filing::episode_reference(repo, episode),
        evidence: format!("moot: the landing stall on {repo} ended\n{reading}"),
    }
}

fn is_stalled(l: &RepoLanding, now_ms: u64, cfg: &Config) -> bool {
    waited_s(l, now_ms).is_some_and(|w| w >= cfg.stall_s)
}

/// The wait clause when every bead waiting on `l` is held by a live prerequisite.
fn dependency_wait(l: &RepoLanding, snap: &Snapshot) -> Option<String> {
    let state_of = |id: &str| snap.states.get(id).cloned();
    let waits: Option<Vec<(String, String, String)>> = l
        .beads
        .iter()
        .map(|b| {
            dependency::live_blocker(b, &snap.blocked, &state_of)
                .map(|(dep, state)| (b.clone(), dep, state))
        })
        .collect();
    dependency::clause(&waits?)
}

fn past_halt(carry: &Carry, now_ms: u64, bound_s: u64) -> bool {
    (now_ms / 1000).saturating_sub(carry.resumed_at) >= bound_s
}

fn stall_id(repo: &str) -> String {
    format!("stall/{repo}")
}

fn blind_condition(line: String) -> Standing {
    Standing {
        id: "blind".into(),
        subject: "all".into(),
        line,
    }
}

fn unlanded_id(batch: &str) -> String {
    format!("unlanded/{batch}")
}

fn unlanded_line(u: &Unlanded) -> String {
    match &u.refusal {
        // No age: the line holds still while the refusal does.
        Some(refusal) => format!(
            "P0 {}: round {} has not landed (still {}), its land was refused: {refusal}",
            u.repo, u.batch, u.state
        ),
        None => {
            let landing = match &u.landing {
                None => "no land effect is running for it".to_string(),
                Some(l) if l.ended => format!("its land ended without landing (last {})", l.last()),
                Some(l) => format!(
                    "its land went silent at {} (last {})",
                    stamp(l.at),
                    l.last()
                ),
            };
            format!(
                "P0 {}: round {} passed {}s ago and has not landed (still {}): {landing}",
                u.repo, u.batch, u.age_s, u.state
            )
        }
    }
}

fn undated_line(l: &RepoLanding) -> String {
    let bead = l.undated.as_deref().unwrap_or_default();
    format!("P2 {}: data defect — waiting bead {bead} has a null `since` in its lifecycle row (spira-lc list --state SUBMITTED,CERTIFIED,IN_DELIVERY), so its wait is unknown and no stall is judged for it", l.repo)
}

pub fn decide(carry: &Carry, snap: &Snapshot, now_ms: u64, cfg: &Config) -> Verdict {
    let mut v = judge(carry, snap, now_ms, cfg);
    v.acts.extend(stand(
        TAG,
        &mut v.carry.published,
        &v.carry.conditions,
        now_ms,
    ));
    v
}

fn judge(carry: &Carry, snap: &Snapshot, now_ms: u64, cfg: &Config) -> Verdict {
    let mut next = carry.clone();
    let mut acts = vec![];
    if let Some(h) = &snap.halt {
        next.halted = h.held_text(now_ms / 1000);
        next.blind_since_ms = None;
        if snap.readable {
            next.restarting = None;
        }
        next.resumed_at = now_ms / 1000;
        return Verdict { carry: next, acts };
    }
    next.halted.clear();
    if !snap.readable {
        let orphaned = snap.maintenance.as_ref().filter(|m| !m.owner_alive);
        conditions::drop_orphans(&mut next.conditions, orphaned.map(|m| m.since));
        if let Some(m) = &snap.maintenance {
            if !m.owner_alive {
                conditions::lead(
                    &mut next.conditions,
                    conditions::orphan(m.since, maintenance_orphaned(m)),
                );
            }
            return Verdict { carry: next, acts };
        }
        if snap.store_down {
            if let Some(a) = &snap.activation {
                next.restarting = Some(a.clone());
                return Verdict { carry: next, acts };
            }
            if let Some(a) = &carry.restarting {
                if !carry.blind {
                    let page = restart_overrun(a, cfg.activation_bound_s, &snap.why);
                    conditions::lead(&mut next.conditions, blind_condition(page));
                    next.blind = true;
                }
                return Verdict { carry: next, acts };
            }
        }
        let since = *next.blind_since_ms.get_or_insert(now_ms);
        let blind_ms = now_ms.saturating_sub(since);
        let refusal = if snap.why.is_empty() {
            String::new()
        } else {
            format!(" ({})", snap.why)
        };
        let page = format!("P0 BLIND: the landings cannot be read{refusal} for {}s, so landing stalls are not being checked", blind_ms / 1000);
        if blind_ms > cfg.stall_s.saturating_mul(1000) {
            next.blind = true;
        }
        if next.blind {
            conditions::lead(&mut next.conditions, blind_condition(page));
        }
        return Verdict { carry: next, acts };
    }
    next.blind = false;
    next.blind_since_ms = None;
    next.restarting = None;

    next.waiting_on.clear();
    follow_rounds(&mut next, carry, snap, now_ms / 1000);
    let ended: Vec<(String, u64)> = carry
        .stalled
        .iter()
        .filter(|(repo, episode)| {
            !snap.landings.iter().any(|l| {
                l.repo == **repo && l.last_landing == **episode && is_stalled(l, now_ms, cfg)
            })
        })
        .map(|(r, e)| (r.clone(), *e))
        .collect();
    for (repo, episode) in ended {
        next.stalled.remove(&repo);
        let c = cleared(
            &repo,
            episode,
            snap.landings.iter().find(|l| l.repo == repo),
        );
        next.closing.insert(c.reference.clone(), c);
    }
    acts.extend(next.closing.values().map(|c| {
        request(
            CLOSE,
            format!("{NAME}:close:{}", c.reference),
            serde_json::to_string(c).unwrap_or_default(),
            FILE_DEADLINE_MS,
        )
    }));
    let mut fresh: Vec<Standing> = vec![];
    for l in snap.landings.iter().filter(|l| is_stalled(l, now_ms, cfg)) {
        if next.stalled.get(&l.repo) == Some(&l.last_landing) {
            continue;
        }
        if !past_halt(carry, now_ms, cfg.stall_s) {
            continue;
        }
        if let Some(clause) = dependency_wait(l, snap) {
            if carry.waiting_on.get(&l.repo) != Some(&clause) {
                acts.push(report(
                    now_ms,
                    &format!(
                        "{}: landing waits on a dependency — {clause}; no incident filed",
                        l.repo
                    ),
                ));
            }
            next.waiting_on.insert(l.repo.clone(), clause);
            continue;
        }
        let in_hand = snap.rounds.iter().any(|r| {
            r.repo == l.repo
                && (r.mending_until.is_some() || r.ci_due.is_some_and(|due| now_ms / 1000 < due))
        });
        if in_hand || freshest(l, snap, &next.rounds, now_ms).is_some_and(|(_, q)| q < cfg.stall_s) {
            continue;
        }
        let f = stall_filing(l, snap, &next.rounds, now_ms, cfg);
        next.stalled.insert(f.repo.clone(), f.last_landing);
        fresh.push(Standing {
            id: stall_id(&f.repo),
            subject: f.repo.clone(),
            line: f.line.clone(),
        });
        acts.push(request(
            FILE,
            format!("{NAME}:file:{}:{}", f.repo, f.last_landing),
            serde_json::to_string(&f).unwrap_or_default(),
            FILE_DEADLINE_MS,
        ));
    }

    // The grace after a halt holds back a new page, never one already standing.
    let overdue = |u: &Unlanded| {
        u.age_s >= cfg.passed_grace_s
            && !u.landing_moves(now_ms / 1000)
            && (past_halt(carry, now_ms, cfg.passed_grace_s)
                || carry
                    .conditions
                    .iter()
                    .any(|c| c.id == unlanded_id(&u.batch)))
    };
    let stuck: Vec<&Unlanded> = snap
        .unlanded
        .iter()
        .filter(|u| u.refusal.is_some() || overdue(u))
        .collect();

    if !snap.records.clear.is_empty() {
        acts.push(request(
            CLEAR,
            format!("{NAME}:clear:{now_ms}"),
            serde_json::to_string(&snap.records.clear).unwrap_or_default(),
            DEADLINE_MS,
        ));
    }
    let mut standing: Vec<Standing> = vec![];
    for l in snap
        .landings
        .iter()
        .filter(|l| next.stalled.contains_key(&l.repo))
    {
        standing.push(Standing {
            id: stall_id(&l.repo),
            subject: l.repo.clone(),
            line: stall_filing(l, snap, &next.rounds, now_ms, cfg).line,
        });
    }
    standing.extend(
        snap.landings
            .iter()
            .filter(|l| undated(l))
            .map(|l| Standing {
                id: format!("undated/{}", l.repo),
                subject: l.repo.clone(),
                line: undated_line(l),
            }),
    );
    standing.extend(stuck.iter().map(|u| Standing {
        id: unlanded_id(&u.batch),
        subject: u.repo.clone(),
        line: unlanded_line(u),
    }));
    standing.extend(snap.records.held.iter().map(|h| Standing {
        id: conditions::digest_id("held/", h),
        subject: "all".into(),
        line: format!("P0 round record refused clearing: {h}"),
    }));
    let mut held = conditions::keep(&carry.conditions, standing);
    // A refusal is news on a page already standing, so it takes the kept words' place.
    for u in stuck.iter().filter(|u| u.refusal.is_some()) {
        let id = unlanded_id(&u.batch);
        for c in held.iter_mut().filter(|c| c.id == id) {
            c.line = unlanded_line(u);
        }
    }
    next.conditions = conditions::bounded(held);
    for stall in fresh {
        next.conditions.retain(|c| c.id != stall.id);
        conditions::lead(&mut next.conditions, stall);
    }
    Verdict { carry: next, acts }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct BatcherRepo {
    blocked: BTreeMap<String, String>,
    land_attempts: Vec<LandAttempt>,
    batch: Option<String>,
    leg: Option<String>,
    leg_head: String,
    /// The rounds stacked on this one.
    above: Vec<BatcherRepo>,
}

/// Each batch's certify leg as the batchers carry it, named with the head it certifies.
fn certify_legs(repos: &[BatcherRepo], out: &mut BTreeMap<String, String>) {
    for r in repos {
        if let (Some(batch), Some(leg)) = (&r.batch, &r.leg) {
            if leg.rsplit_once('.').is_some_and(|(_, w)| w.starts_with("certify")) {
                out.insert(batch.clone(), format!("{leg}@{}", r.leg_head));
            }
        }
        certify_legs(&r.above, out);
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Batcher {
    repos: BTreeMap<String, BatcherRepo>,
}

/// Every repo's entry in either batcher's carry.
fn batcher_repos(facts: Result<&Facts, &str>) -> Vec<BatcherRepo> {
    let Ok(facts) = facts else {
        return Vec::new();
    };
    BATCHERS
        .iter()
        .flat_map(|b| {
            facts
                .carry::<Batcher>(b)
                .ok()
                .flatten()
                .unwrap_or_default()
                .repos
                .into_values()
        })
        .collect()
}

/// The line `u`'s head was last refused a landing with. A lost outcome says nothing either way,
/// and a refusal of a head the round has since left says nothing of this one.
fn land_refusal(repos: &[BatcherRepo], u: &Unlanded) -> Option<String> {
    let last = repos
        .iter()
        .flat_map(|r| &r.land_attempts)
        .filter(|a| a.batch == u.batch && a.verdict != LandVerdict::Lost)
        .max_by_key(|a| a.at_ms)?;
    let same_head = last.head.is_empty() || u.head.is_empty() || last.head == u.head;
    if !(last.verdict.refused() && same_head) {
        return None;
    }
    let line = last.cause.lines().rev().find(|l| !l.trim().is_empty());
    Some(line.unwrap_or("(no stderr)").trim().to_string())
}

/// Every pool member either batcher refused, mapped to its first unlanded prerequisite.
pub fn batcher_blocks(facts: Result<&Facts, &str>) -> BTreeMap<String, String> {
    batcher_repos(facts)
        .into_iter()
        .flat_map(|r| r.blocked)
        .collect()
}

/// What the observe is asked: the time, the beads whose hold releases it reads, and what is published.
pub fn observe_input(now_ms: u64, history: &[String], published: &Published) -> String {
    conditions::asked_with(
        serde_json::json!({ "now": now_ms / 1000, "history": history }),
        TAG,
        published,
    )
}

/// `snap` as a failed store read leaves it: nothing read, the markers the observe saw kept.
fn store_down(snap: Snapshot, why: String) -> Snapshot {
    Snapshot {
        readable: false,
        store_down: true,
        why,
        halt: snap.halt,
        activated_at: snap.activated_at,
        activation: snap.activation,
        maintenance: snap.maintenance,
        ..Default::default()
    }
}

/// How far the declared reads take the observe's snapshot towards a whole one.
enum Completion {
    Whole(Box<Snapshot>),
    /// The prerequisite rows read do not cover these idle prerequisites.
    Prerequisites(BTreeSet<String>),
    /// The observe has not read these beads' hold releases.
    History(Vec<String>),
    /// The observe has not read these forge batches' CI runs.
    Runs(Vec<RunAsk>),
}

/// The observe's snapshot, with the counts the declared store reads make.
fn complete(
    snap: Snapshot,
    facts: Result<&Facts, &str>,
    carry: &Carry,
    now_ms: u64,
    cfg: &Config,
) -> Completion {
    let down = |snap: Snapshot, why: String| Completion::Whole(Box::new(store_down(snap, why)));
    let facts = match facts {
        Ok(f) => f,
        Err(why) => return down(snap, format!("declared reads: {why}")),
    };
    let read = |fact: &str, what: &str| {
        facts
            .read(fact)
            .and_then(rows::listed)
            .map_err(|e| format!("{what}: {e}"))
    };
    let live = match read(LIVE_ROWS, "waiting rows") {
        Ok(l) => l,
        Err(e) => return down(snap, e),
    };
    let mut states = rows::prerequisite_states(&live);
    let blocked = rows::store_blocks(&live);
    let mut waiting = rows::waiting(&live);
    rows::leave_out(&mut waiting, &snap.reserved, &snap.stopped);
    let idle = rows::idle(&waiting, &blocked, &states);
    let asked: BTreeSet<String> = carry
        .asking
        .split(',')
        .filter(|id| *id != NO_IDS)
        .map(str::to_string)
        .collect();
    if !idle.is_subset(&asked) {
        return Completion::Prerequisites(idle);
    }
    if !idle.is_empty() {
        match read(PREREQUISITES, "prerequisite rows") {
            Ok(rows) => states.extend(
                rows::prerequisite_states(&rows)
                    .into_iter()
                    .filter(|(id, _)| idle.contains(id)),
            ),
            Err(e) => return down(snap, e),
        }
    }
    let batches = match read(ROUNDS, "batches") {
        Ok(b) => b,
        Err(e) => return down(snap, e),
    };
    let now = now_ms / 1000;
    let mut landings = snap.landings.clone();
    rows::stamp_landings(&mut landings, &batches);
    let mut dated = BTreeSet::new();
    loop {
        rows::stamp_waiting(&mut landings, &waiting);
        let next = landings
            .iter()
            .filter(|l| is_stalled(l, now_ms, cfg))
            .filter_map(|l| l.oldest.as_ref())
            .map(|o| o.bead.clone())
            .find(|b| !dated.contains(b));
        let Some(bead) = next else { break };
        match snap.released.get(&bead) {
            Some(released) => rows::release(&mut waiting, &bead, *released),
            None => {
                let asked = snap.released.keys().cloned().chain([bead]);
                return Completion::History(asked.collect());
            }
        }
        dated.insert(bead);
    }
    let runs: Vec<RunAsk> = rows::forge_runs(&batches)
        .into_iter()
        .filter(|a| {
            landings
                .iter()
                .any(|l| l.repo == a.repo && is_stalled(l, now_ms, cfg))
        })
        .collect();
    if runs.iter().any(|a| !snap.runs.contains_key(&a.batch)) {
        return Completion::Runs(runs);
    }
    let mut rounds = rows::open_rounds(&batches, &snap.runs);
    rows::repairs(&mut rounds, &batches, &snap.mendings, now);
    let mut legs = BTreeMap::new();
    certify_legs(&batcher_repos(Ok(facts)), &mut legs);
    for r in &mut rounds {
        r.steps.extend(legs.get(&r.batch).map(|l| format!("certify {l}")));
        r.slot_waiting = snap.slot_waiting.contains(&r.batch);
        if r.slot_waiting {
            r.phase = "waiting for the host round slot".into();
        }
    }
    Completion::Whole(Box::new(Snapshot {
        repos: rows::round_counts(&batches),
        unlanded: rows::unlanded_rounds(&batches, now),
        oldest_round: batches.iter().filter_map(rows::last_at).min(),
        rounds,
        landings,
        states,
        blocked,
        ..snap
    }))
}

/// The decision on a whole snapshot.
pub fn judged(carry: &Carry, snap: &Snapshot, now_ms: u64, cfg: &Config) -> Decision<Carry> {
    let v = decide(carry, snap, now_ms, cfg);
    let next_wake_ms = due(&v.carry, snap, now_ms, cfg);
    Decision {
        effects: v.acts,
        carry: v.carry,
        next_wake_ms,
    }
}

fn probe(input: String) -> Effect {
    Effect::Probe(Request {
        name: OBSERVE.into(),
        key: OBSERVE.into(),
        input,
        deadline_ms: DEADLINE_MS,
    })
}

/// `asked`, the observe's input, with what else it is to read under `key`.
fn asking(asked: &str, key: &str, what: serde_json::Value) -> String {
    let mut input = serde_json::from_str::<serde_json::Value>(asked)
        .ok()
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    input[key] = what;
    input.to_string()
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        let mut ids = text(&["list", "--ids"]);
        ids.push(Arg::carried("/asking", NO_IDS)); // not a path: a JSON pointer into the carry
        let mut asks: Vec<Ask> = BATCHERS.iter().map(|b| Ask::carry(b)).collect();
        asks.extend([
            Ask::read(
                LIVE_ROWS,
                text(&["list", "--state", &dependency::LIVE.join(",")]),
            ),
            Ask::read(PREREQUISITES, ids),
            Ask::read(
                ROUNDS,
                text(&["list", "--batches", "--window", ROUNDS_WINDOW_S]),
            ),
        ]);
        Decide { asks }
    }
}

fn input_of<T: serde::de::DeserializeOwned>(asked: &Asked) -> Option<T> {
    serde_json::from_str(&asked.input).ok()
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const HEARS: &'static [&'static str] = &[task_names::ROUND_LAND_REFUSED];

    const WATCHES: &'static [decider::Watch] = &[
        decider::Watch::File(decider::Root::Run, "release/machine"),
        decider::Watch::File(decider::Root::Run, "store-maintenance.json"),
        decider::Watch::TreeTo(decider::Root::Queue, 1),
        decider::Watch::RepoMap,
    ];

    const TOPICS: &'static [&'static str] = &["ref/@land", "world/state"];

    const ROWS: &'static [Row] = &[
        Row::Field("asking"),
        Row::Field("blind"),
        Row::Field("blind_since_ms"),
        Row::Field("restarting"),
        Row::Map("stalled"),
        Row::Map("closing"),
        Row::Field("halted"),
        Row::Field("resumed_at"),
        Row::Map("rounds"),
        Row::Map("progressed"),
        Row::Map("waiting_on"),
        Row::Field("conditions"),
        Row::Map("published"),
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let number = |key: &str| -> Result<u64, String> {
            let raw = values.get(key)?;
            raw.trim()
                .parse()
                .map_err(|_| format!("{key} must be a whole number, got {raw:?}"))
        };
        Ok(Config {
            stall_s: number("SPIRA_THROUGHPUT_STALL_SECS")?,
            passed_grace_s: number("SPIRA_THROUGHPUT_PASSED_GRACE")?,
            activation_bound_s: number("SPIRA_ACTIVATION_STORE_BOUND")?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let (was, now_ms, cfg) = (input.carried, input.now_ms, input.config);
        let decided = |(carry, effects): (Carry, Vec<Effect>)| Decision {
            effects,
            carry,
            next_wake_ms: None,
        };
        let unchanged = || decided((was.clone(), vec![]));
        let Event::Answered { asked, outcome } = input.event else {
            if matches!(input.event, Event::Woke | Event::Heard { .. }) {
                let input = observe_input(now_ms, &[], &was.published);
                return decided((was.clone(), vec![probe(input)]));
            }
            return unchanged();
        };
        match (asked.name.as_str(), outcome) {
            (OBSERVE, Outcome::Succeeded(body)) => {
                let Ok(mut snap) = serde_json::from_str::<Snapshot>(body) else {
                    return unchanged();
                };
                if snap.readable && snap.halt.is_none() {
                    snap = match complete(snap, input.facts, was, now_ms, cfg) {
                        Completion::Whole(whole) => *whole,
                        Completion::Prerequisites(idle) => {
                            let next = Carry {
                                asking: idle.into_iter().collect::<Vec<_>>().join(","),
                                ..was.clone()
                            };
                            let quiet = (next != *was).then_some(Effect::CarryUnjournaled);
                            return Decision {
                                effects: quiet
                                    .into_iter()
                                    .chain([probe(asked.input.clone())])
                                    .collect(),
                                carry: next,
                                next_wake_ms: None,
                            };
                        }
                        Completion::History(beads) => {
                            let input = asking(&asked.input, "history", serde_json::json!(beads));
                            return decided((was.clone(), vec![probe(input)]));
                        }
                        Completion::Runs(runs) => {
                            let input = asking(&asked.input, "runs", serde_json::json!(runs));
                            return decided((was.clone(), vec![probe(input)]));
                        }
                    };
                }
                snap.blocked.extend(batcher_blocks(input.facts));
                let repos = batcher_repos(input.facts);
                for u in &mut snap.unlanded {
                    u.refusal = land_refusal(&repos, u);
                }
                judged(was, &snap, now_ms, cfg)
            }
            (CLOSE, Outcome::Succeeded(_)) => match input_of::<Closing>(asked) {
                Some(c) => {
                    let mut next = was.clone();
                    next.closing.remove(&c.reference);
                    decided((next, vec![]))
                }
                None => unchanged(),
            },
            (
                PUBLISH,
                Outcome::TimedOut {
                    lost_at_restart: true,
                },
            ) => {
                let lost = input_of::<Change>(asked)
                    .and_then(|lost| resend(&lost, &was.published))
                    .map(Effect::Publish);
                decided((was.clone(), lost.into_iter().collect()))
            }
            _ => unchanged(),
        }
    }
}

#[cfg(test)]
mod tests;
