//! # watch.throughput — the landing stall
//!
//! Every minute, per registered repo: an unheld bead SUBMITTED, CERTIFIED or IN_DELIVERY there that
//! has waited `SPIRA_THROUGHPUT_STALL_SECS` with nothing landing (counted from the latest of its
//! entering that state, its last hold being lifted and the last landing) is a stall, named by its oldest bead. A stall files one express P0 incident
//! (hourly landings, the repo's rounds, the last landing) for the ops lane to root-cause and
//! repair; once the filing succeeded the stall is held on its topic. The episode is cleared by the
//! next landing; a bead parked IN_DELIVERY as `delivered-certifies-nothing` is deliberate and never waiting; a stall older than the 24 h landing window is one episode. A low trailing-day rate alone triggers nothing, and nothing here halts the world.
//!
//! A stall whose every waiting bead is held back by a prerequisite (its row's `blocked_by`, or the
//! batcher's refusal) that is itself WORKING, SUBMITTED, CERTIFIED or IN_DELIVERY is a dependency
//! wait: no incident, one report per episode, and the row's `waiting_on`. The rule is
//! `watchers::dependency`, shared with `watch.transitions`; a waiting bead with no live blocker
//! (an idle prerequisite, or none) files as any stall, naming the oldest bead's prerequisite.
//!
//! A second condition, per repo, is held (and stops nothing) when `SPIRA_THROUGHPUT_ABANDON_COUNT`
//! rounds were abandoned inside `SPIRA_THROUGHPUT_ABANDON_WINDOW` seconds with no landing.
//!
//! Two more per-repo conditions page and stop nothing. A repo whose rounds pass CI far more often
//! than they land (landed under `SPIRA_THROUGHPUT_RATIO_MIN_PCT` per cent of passing runs, once
//! there are `SPIRA_THROUGHPUT_RATIO_MIN_RUNS` of them) is held, and so is a round that passed and
//! has not landed within `SPIRA_THROUGHPUT_PASSED_GRACE` seconds. Round record files naming a round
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
//! A filed stall episode, an undated waiting bead, an abandon-count breach, a ratio breach and an
//! unlanded passed round are held on `watch/throughput/<repo>`, BLIND and a refused record on
//! `watch/throughput/all`, each in the words it was first held with. Conditions past the stored
//! row's bound are counted (`and N more`), not named. A dependency wait is a report on
//! `watch/throughput/event`, not a condition.

use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_config::process::cfg_parse;
use std::collections::BTreeMap;

use crate::tasks::d::pattern;
use crate::watch_topics::{self, Published, Standing};
use crate::watchers::dependency;
use crate::watchers::halt::Halt;
use crate::watchers::{carried, WATCH_PUBLISH};

pub const NAME: &str = "watch.throughput";
pub const STREAM: &str = "watch.throughput";
pub const TICK: EventKindTag = "watch.throughput.tick";
pub const STATE: EventKindTag = "watch.throughput.state";
pub const OBSERVE: &str = "watch.throughput.observe";
pub const FILE: &str = "watch.throughput.file";
pub const CLEAR: &str = "watch.throughput.clear";
pub const CLOSE: &str = "watch.throughput.close";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE, CLEAR, CLOSE, WATCH_PUBLISH];
pub const KEYS: &[&str] = &[
    "SPIRA_THROUGHPUT_STALL_SECS",
    "SPIRA_THROUGHPUT_ABANDON_COUNT",
    "SPIRA_THROUGHPUT_ABANDON_WINDOW",
    "SPIRA_THROUGHPUT_RATIO_MIN_PCT",
    "SPIRA_THROUGHPUT_RATIO_MIN_RUNS",
    "SPIRA_THROUGHPUT_PASSED_GRACE",
    "SPIRA_ACTIVATION_STORE_BOUND",
    "SPIRA_ID_PREFIX",
];
pub const CADENCE_MS: u64 = 60_000;
const DEADLINE_MS: u64 = 60_000;

/// What an observe's store calls share: the deadline less a margin for the rest of the observe.
pub const STORE_BOUND: std::time::Duration = std::time::Duration::from_millis(DEADLINE_MS - 10_000);
const FILE_DEADLINE_MS: u64 = 120_000;
const TAG: &str = "throughput";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub stall_s: u64,
    pub abandon_count: u64,
    pub abandon_window_s: u64,
    pub ratio_min_pct: u64,
    pub ratio_min_runs: u64,
    pub passed_grace_s: u64,
    pub activation_bound_s: u64,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            stall_s: cfg_parse("SPIRA_THROUGHPUT_STALL_SECS")?,
            abandon_count: cfg_parse("SPIRA_THROUGHPUT_ABANDON_COUNT")?,
            abandon_window_s: cfg_parse("SPIRA_THROUGHPUT_ABANDON_WINDOW")?,
            ratio_min_pct: cfg_parse("SPIRA_THROUGHPUT_RATIO_MIN_PCT")?,
            ratio_min_runs: cfg_parse("SPIRA_THROUGHPUT_RATIO_MIN_RUNS")?,
            passed_grace_s: cfg_parse("SPIRA_THROUGHPUT_PASSED_GRACE")?,
            activation_bound_s: cfg_parse("SPIRA_ACTIVATION_STORE_BOUND")?,
        })
    }
}

/// One repo's rounds: over the day, and over the abandon window.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRounds {
    pub repo: String,
    pub cut: u64,
    pub abandoned: u64,
    pub landed: u64,
    pub abandoned_recent: u64,
    pub landed_recent: u64,
    /// Test passes that ended green over the day, whether or not their round landed.
    pub green_runs: u64,
}

/// A round that passed CI and has not reached a landed state, and how long it has sat there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unlanded {
    pub repo: String,
    pub batch: String,
    pub state: String,
    pub age_s: u64,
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

pub(crate) fn waited_s(l: &RepoLanding, now_ms: u64) -> Option<u64> {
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
    pub activation: Option<crate::watchers::Activation>,
    /// A store maintenance whose hold is on.
    #[serde(default)]
    pub maintenance: Option<spira_world::freeze::Maintenance>,
    /// Epoch seconds of the oldest round of the day, and of the oldest abandoned or landed one inside the abandon window: when either leaves its window a count moves.
    #[serde(default)]
    pub oldest_round: Option<u64>,
    #[serde(default)]
    pub oldest_recent_round: Option<u64>,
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// BLIND is held and there has been no good read since.
    pub blind: bool,
    /// When the landings first went unreadable; none while they read.
    pub blind_since_ms: Option<u64>,
    /// The activation whose restart the store was last seen down for; none once a read is good.
    pub restarting: Option<crate::watchers::Activation>,
    /// Repo → the last landing of the stall episode already filed.
    pub stalled: BTreeMap<String, u64>,
    /// Reference → an ended episode's close, until the store has taken it.
    pub closing: BTreeMap<String, Closing>,
    /// What holds the stall conditions while the work plane is halted; empty when it is not.
    pub halted: String,
    /// The last time a halt was seen: no wait counts from before it.
    pub resumed_at: u64,
    /// Repo → the clause of the dependency wait its stall is excused by.
    pub waiting_on: BTreeMap<String, String>,
    /// The conditions standing, in line order, and what is held on the broker for them.
    pub conditions: Vec<Standing>,
    pub published: Published,
}

/// What the observe reads besides the stores: the halt and maintenance markers, the release records, the queue's round record files, and the landing refs.
pub fn files(s: &crate::settings::Settings) -> Vec<std::path::PathBuf> {
    let run = &s.world.run_dir;
    let queue = &s.world.queue_dir;
    let repos = std::fs::read_dir(queue)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir());
    let mut out = vec![
        run.join("world.halted"),
        run.join("release/machine"),
        spira_world::freeze::maintenance_path(run),
        queue.clone(),
    ];
    out.extend(repos);
    out.extend(crate::tasks::repo_map_files(s));
    out.sort();
    out.dedup();
    out
}

/// The first moment after `now_ms` at which something this snapshot is waiting on lapses: a landing's stall, the blind bound, a passed round's grace, the halt grace, a round leaving the abandon or day window, an activation window.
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
    at.extend(
        snap.unlanded
            .iter()
            .map(|u| now.saturating_sub(u.age_s) + cfg.passed_grace_s),
    );
    at.extend(
        snap.oldest_recent_round
            .map(|t| t + cfg.abandon_window_s + 1),
    );
    at.extend(snap.oldest_round.map(|t| t + 24 * 3600 + 1));
    at.into_iter()
        .map(|t| t * 1000)
        .filter(|t| *t > now_ms)
        .min()
}

pub struct Verdict {
    pub carry: Carry,
    pub acts: Vec<EffectSpec>,
}

fn report(now_ms: u64, line: &str) -> EffectSpec {
    watch_topics::report(TAG, line, now_ms)
}

fn stall_filing(l: &RepoLanding, snap: &Snapshot, now_ms: u64, cfg: &Config) -> Filing {
    let rounds = snap.repos.iter().find(|r| r.repo == l.repo);
    let hourly: Vec<String> = l.hourly.iter().map(u64::to_string).collect();
    let since = if l.last_landing == 0 {
        "no landing in the last 24h".to_string()
    } else {
        format!(
            "last landing {} ({}s ago)",
            crate::watchers::iso8601(l.last_landing),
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
        "landing stalled on {}: {} beads waiting, {oldest}",
        l.repo, l.waiting
    );
    let body = format!("## Problem\nNo bead has landed on {} for at least {}s while {} sit unheld in SUBMITTED, CERTIFIED or IN_DELIVERY there.\n\n## Evidence\n- {oldest}\n- {since}\n- landings per hour over 24h, oldest first: {}\n- rounds over 24h: {rounds}\n\n## Ask\nRoot-cause why landing stopped and repair it. Nothing was halted.\n", l.repo, cfg.stall_s, l.waiting, hourly.join(" "));
    let line = format!("P0 {}: landing stalled — {} beads waiting, {oldest}, {since}; incident filed for the ops lane", l.repo, l.waiting);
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
            crate::watchers::iso8601(g.at)
        ),
        _ => "no landing ended it: the waiting beads are gone or held".to_string(),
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
    format!(
        "P0 {}: round {} passed {}s ago and has not landed (still {})",
        u.repo, u.batch, u.age_s, u.state
    )
}

fn undated_line(l: &RepoLanding) -> String {
    let bead = l.undated.as_deref().unwrap_or_default();
    format!("P2 {}: data defect — waiting bead {bead} has a null `since` in its lifecycle row (spira-lc list --state SUBMITTED,CERTIFIED,IN_DELIVERY), so its wait is unknown and no stall is judged for it", l.repo)
}

fn starved_line(r: &RepoRounds, cfg: &Config) -> String {
    format!(
        "P0 {}: {} abandoned rounds and 0 landings in {}s — rounds are being cut and thrown away",
        r.repo, r.abandoned_recent, cfg.abandon_window_s
    )
}

fn diluted_line(r: &RepoRounds, cfg: &Config) -> String {
    format!("P0 {}: {} landed against {} passing test runs in 24h, under {}% — rounds pass and do not land", r.repo, r.landed, r.green_runs, cfg.ratio_min_pct)
}

pub fn decide(carry: &Carry, snap: &Snapshot, now_ms: u64, cfg: &Config) -> Verdict {
    let mut v = judge(carry, snap, now_ms, cfg);
    v.acts.extend(watch_topics::stand(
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
        let orphaned = snap
            .maintenance
            .as_ref()
            .filter(|m| !spira_world::freeze::owner_alive(m));
        watch_topics::drop_orphans(&mut next.conditions, orphaned.map(|m| m.since));
        if let Some(m) = &snap.maintenance {
            if !spira_world::freeze::owner_alive(m) {
                watch_topics::lead(
                    &mut next.conditions,
                    watch_topics::orphan(m.since, crate::watchers::maintenance_orphaned(m)),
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
                    let page =
                        crate::watchers::restart_overrun(a, cfg.activation_bound_s, &snap.why);
                    watch_topics::lead(&mut next.conditions, blind_condition(page));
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
            watch_topics::lead(&mut next.conditions, blind_condition(page));
        }
        return Verdict { carry: next, acts };
    }
    next.blind = false;
    next.blind_since_ms = None;
    next.restarting = None;

    next.waiting_on.clear();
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
        EffectSpec::keyed(
            CLOSE,
            format!("{NAME}:close:{}", c.reference),
            serde_json::to_string(c).unwrap_or_default(),
            FILE_DEADLINE_MS,
        )
    }));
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
        let f = stall_filing(l, snap, now_ms, cfg);
        acts.push(EffectSpec::keyed(
            FILE,
            format!("{NAME}:file:{}:{}", f.repo, f.last_landing),
            serde_json::to_string(&f).unwrap_or_default(),
            FILE_DEADLINE_MS,
        ));
    }

    let starving: Vec<&RepoRounds> = snap
        .repos
        .iter()
        .filter(|r| r.abandoned_recent >= cfg.abandon_count && r.landed_recent == 0)
        .collect();
    let diluted: Vec<&RepoRounds> = snap
        .repos
        .iter()
        .filter(|r| {
            r.green_runs >= cfg.ratio_min_runs && r.landed * 100 < r.green_runs * cfg.ratio_min_pct
        })
        .collect();
    // The grace after a halt holds back a new page, never one already standing.
    let stuck: Vec<&Unlanded> = snap
        .unlanded
        .iter()
        .filter(|u| u.age_s >= cfg.passed_grace_s)
        .filter(|u| {
            past_halt(carry, now_ms, cfg.passed_grace_s)
                || carry
                    .conditions
                    .iter()
                    .any(|c| c.id == unlanded_id(&u.batch))
        })
        .collect();

    if !snap.records.clear.is_empty() {
        acts.push(EffectSpec::keyed(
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
            line: stall_filing(l, snap, now_ms, cfg).line,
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
    standing.extend(starving.iter().map(|r| Standing {
        id: format!("starved/{}", r.repo),
        subject: r.repo.clone(),
        line: starved_line(r, cfg),
    }));
    standing.extend(diluted.iter().map(|r| Standing {
        id: format!("diluted/{}", r.repo),
        subject: r.repo.clone(),
        line: diluted_line(r, cfg),
    }));
    standing.extend(stuck.iter().map(|u| Standing {
        id: unlanded_id(&u.batch),
        subject: u.repo.clone(),
        line: unlanded_line(u),
    }));
    standing.extend(snap.records.held.iter().map(|h| Standing {
        id: watch_topics::digest_id("held/", h),
        subject: "all".into(),
        line: format!("P0 round record refused clearing: {h}"),
    }));
    next.conditions = watch_topics::bounded(watch_topics::keep(&carry.conditions, standing));
    Verdict { carry: next, acts }
}

pub struct WatchThroughput {
    pub config: Result<Config, String>,
}

impl WatchThroughput {
    pub fn new(config: Config) -> Self {
        WatchThroughput { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        WatchThroughput {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.throughput/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self)
            .with_refused(refused)
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("blind"),
    runtime::rows::Part::Field("blind_since_ms"),
    runtime::rows::Part::Field("restarting"),
    runtime::rows::Part::Map {
        name: "stalled",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "closing",
        drop: &[],
    },
    runtime::rows::Part::Field("halted"),
    runtime::rows::Part::Field("resumed_at"),
    runtime::rows::Part::Map {
        name: "waiting_on",
        drop: &[],
    },
    runtime::rows::Part::Field("conditions"),
    runtime::rows::Part::Map {
        name: "published",
        drop: &[],
    },
];

impl Handler for WatchThroughput {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            let input = match &self.config {
                Ok(c) => watch_topics::asked_with(
                    serde_json::json!({ "now": ev.at / 1000, "abandon_window_s": c.abandon_window_s, "stall_s": c.stall_s }),
                    TAG,
                    &carried::<Carry>(view, &ev.stream, STATE).published,
                ),
                Err(_) => String::new(),
            };
            return pattern::tick(ev, OBSERVE, input, DEADLINE_MS, ev.at + CADENCE_MS);
        }
        if ev.kind.tag == EFFECT_TIMED_OUT {
            let published = carried::<Carry>(view, &ev.stream, STATE).published;
            return watch_topics::again(view, ev, &published)
                .map(Command::Effect)
                .into_iter()
                .collect();
        }
        if let Some(f) = crate::watchers::answered_spec(view, ev)
            .filter(|s| s.name == FILE)
            .and_then(|s| serde_json::from_str::<Filing>(&s.input).ok())
        {
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let mut next = carry.clone();
            next.stalled.insert(f.repo.clone(), f.last_landing);
            let id = stall_id(&f.repo);
            next.conditions.retain(|c| c.id != id);
            watch_topics::lead(
                &mut next.conditions,
                Standing {
                    id,
                    subject: f.repo.clone(),
                    line: f.line.clone(),
                },
            );
            let mut acts = vec![];
            acts.extend(watch_topics::stand(
                TAG,
                &mut next.published,
                &next.conditions,
                ev.at,
            ));
            return pattern::commands(STATE, &carry, &next, acts);
        }
        if let Some(c) = crate::watchers::answered_spec(view, ev)
            .filter(|s| s.name == CLOSE)
            .and_then(|s| serde_json::from_str::<Closing>(&s.input).ok())
        {
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let mut next = carry.clone();
            next.closing.remove(&c.reference);
            return pattern::commands(STATE, &carry, &next, vec![]);
        }
        let Some(mut snap) = pattern::answer::<Snapshot>(view, ev, OBSERVE) else {
            return vec![];
        };
        snap.blocked.extend(dependency::batcher_blocks(view));
        let cfg = match &self.config {
            Ok(c) => c,
            Err(e) => {
                ctx.event().set("config.refused", e.as_str());
                return vec![];
            }
        };
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        let v = decide(&carry, &snap, ev.at, cfg);
        let mut out = pattern::commands(STATE, &carry, &v.carry, v.acts);
        out.extend(due(&v.carry, &snap, ev.at, cfg).map(|at| Command::Due { at }));
        out
    }
}

/// Closes the incident of an ended episode, cause `cleared`.
pub fn close(input: &str) -> Result<String, String> {
    let c: Closing = serde_json::from_str(input).map_err(|e| format!("{CLOSE}: {e}"))?;
    let bd = incident::real::RealBd::from_env()?;
    incident::clear::close_cleared(&incident::clear::Real(bd), &c.reference, &c.evidence)
}

/// The incident for one stall episode, filed express at P0 against the home repo, keyed so a
/// refiling of the same episode bumps the existing bead rather than opening another.
pub fn file(input: &str) -> Result<String, String> {
    let f: Filing = serde_json::from_str(input).map_err(|e| format!("{FILE}: {e}"))?;
    let reference = f.reference();
    incident::intake::file_payload_with(&f.title, f.body.as_bytes(), |env| tune(env, reference))
        .map(|()| format!("filed {}", f.title))
}

fn tune(env: &mut incident::intake::Env, reference: String) {
    env.priority = "0".into();
    env.express = true;
    env.fenrir_exempt = true;
    env.repo = Some(env.home_repo.clone());
    env.reference = Some(reference);
    env.clear = incident::clear::by(incident::clear::LANDING_STALL);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::e::duerig::*;

    #[test_id(tr9olzu)]
    #[test]
    fn a_stall_incident_declares_the_stall_watcher_as_the_detector_that_clears_it() {
        assert_eq!(
            incident::intake::declaration_of(|e| tune(e, "incident:throughput-stall:r:1".into())),
            incident::clear::by(incident::clear::LANDING_STALL)
        );
    }

    #[test_id(tvt2d22)]
    #[test]
    fn a_stall_incident_is_filed_express_p0_against_the_home_repo() {
        crate::fixture::fixture_config_door();
        let mut env = incident::intake::Env::load();
        env.home_repo = "home-x".into();
        env.repo = None;
        env.express = false;
        env.reference = None;
        super::tune(&mut env, "incident:throughput-stall:alpha:7".into());
        assert_eq!(env.repo.as_deref(), Some("home-x"));
        assert_eq!(env.priority, "0");
        assert!(env.express);
        assert_eq!(
            env.reference.as_deref(),
            Some("incident:throughput-stall:alpha:7")
        );
    }

    const STALL_S: u64 = 900;
    const GRACE_S: u64 = 400;
    const ABANDON_S: u64 = 3_000;
    const ACTIVATION_S: u64 = 200;

    fn config() -> Config {
        Config {
            stall_s: STALL_S,
            abandon_count: 3,
            abandon_window_s: ABANDON_S,
            ratio_min_pct: 50,
            ratio_min_runs: 5,
            passed_grace_s: GRACE_S,
            activation_bound_s: ACTIVATION_S,
        }
    }

    fn readable() -> Snapshot {
        Snapshot {
            readable: true,
            ..Snapshot::default()
        }
    }

    fn waiting_since(since: u64) -> Snapshot {
        let oldest = Waiting {
            bead: "sp-a".into(),
            since: Some(since),
        };
        Snapshot {
            landings: vec![RepoLanding {
                repo: "r".into(),
                waiting: 1,
                oldest: Some(oldest),
                beads: vec!["sp-a".into()],
                ..RepoLanding::default()
            }],
            ..readable()
        }
    }

    fn booted_over(
        now_s: u64,
        answers: Vec<Snapshot>,
    ) -> (&'static crate::tasks::Task, runtime::taskrig::TaskRig) {
        booted(
            NAME,
            WatchThroughput::new(config()).registration(),
            now_s * 1000,
            answers.iter().map(json).collect(),
        )
    }

    #[test_id(tx8h7qq)]
    #[test]
    fn a_landing_waiting_arms_its_stall_for_the_moment_the_wait_reaches_the_bound_and_files_it_then(
    ) {
        let since = 1_000_000;
        let (t, mut rig) =
            booted_over(since + 60, vec![waiting_since(since), waiting_since(since)]);
        assert_eq!(asked(&rig, FILE), 0);
        assert_runs_at(t, &mut rig, (STALL_S - 60) * 1000);
        assert_eq!(asked(&rig, FILE), 1);
        assert_quiet_for(t, &mut rig, 3_600_000);
    }

    #[test_id(tw1ubii)]
    #[test]
    fn the_last_landing_moves_the_stall_to_a_bound_after_it() {
        let (since, landed) = (1_000_000, 1_000_300);
        let mut snap = waiting_since(since);
        snap.landings[0].last_landing = landed;
        let (t, mut rig) = booted_over(landed + 10, vec![snap.clone(), snap]);
        assert_runs_at(t, &mut rig, (STALL_S - 10) * 1000);
        assert_eq!(asked(&rig, FILE), 1);
    }

    #[test_id(twqa1tg)]
    #[test]
    fn a_landings_blindness_arms_its_page_for_just_past_the_stall_bound_after_it_began() {
        let blind = Snapshot {
            why: "landings: gone".into(),
            ..Snapshot::default()
        };
        let (t, mut rig) = booted_over(2_000, vec![blind.clone(), blind]);
        assert_eq!(asked(&rig, WATCH_PUBLISH), 0);
        assert_runs_at(t, &mut rig, STALL_S * 1000 + 1);
        assert_eq!(
            asked(&rig, WATCH_PUBLISH),
            1,
            "the blindness stands as a condition once it has outlasted the bound"
        );
    }

    #[test_id(tb8ft5q)]
    #[test]
    fn a_stall_found_just_after_a_halt_is_filed_a_bound_after_the_halt_lifted_and_not_before() {
        let (halted_at, since) = (2_000_000, 1_000_000);
        let halt = Snapshot {
            halt: Some(crate::watchers::halt::Halt {
                since: halted_at,
                why: "test".into(),
            }),
            ..readable()
        };
        let (t, mut rig) = booted_over(
            halted_at,
            vec![halt, waiting_since(since), waiting_since(since)],
        );
        crate::fixture::fixture_config_door();
        let halted_file = (t.files)(&crate::settings::fixture())
            .into_iter()
            .find(|f| f.ends_with("world.halted"))
            .expect("the halt marker is declared");
        rig.advance(10_000).unwrap();
        rig.deliver_files(&[&halted_file.to_string_lossy()])
            .unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(
            asked(&rig, FILE),
            0,
            "a halt only just ended: no stall counts from before it"
        );
        let elapsed = 70;
        assert_runs_at(t, &mut rig, (STALL_S - elapsed) * 1000);
        assert_eq!(asked(&rig, FILE), 1);
    }

    #[test_id(t962cza)]
    #[test]
    fn a_passed_round_not_landed_arms_its_page_for_the_end_of_its_grace() {
        let round = Unlanded {
            repo: "r".into(),
            batch: "b1".into(),
            state: "GREEN".into(),
            age_s: 100,
        };
        let aged = Unlanded {
            age_s: GRACE_S,
            ..round.clone()
        };
        let (t, mut rig) = booted_over(
            5_000,
            vec![
                Snapshot {
                    unlanded: vec![round],
                    ..readable()
                },
                Snapshot {
                    unlanded: vec![aged],
                    ..readable()
                },
            ],
        );
        assert_eq!(asked(&rig, WATCH_PUBLISH), 0);
        assert_runs_at(t, &mut rig, (GRACE_S - 100) * 1000);
        assert_eq!(asked(&rig, WATCH_PUBLISH), 1);
    }

    #[test_id(t4x1rvi)]
    #[test]
    fn the_oldest_round_in_the_abandon_window_arms_the_moment_it_leaves_it() {
        let (now_s, cut_at) = (50_000, 49_000);
        let busy = Snapshot {
            oldest_recent_round: Some(cut_at),
            oldest_round: Some(cut_at),
            ..readable()
        };
        let (t, mut rig) = booted_over(now_s, vec![busy, readable()]);
        assert_runs_at(t, &mut rig, (cut_at + ABANDON_S + 1 - now_s) * 1000);
        assert_quiet_for(t, &mut rig, 3_600_000);
    }

    #[test_id(t8qkn8t)]
    #[test]
    fn the_oldest_round_of_the_day_arms_the_moment_it_leaves_the_day() {
        let (now_s, cut_at) = (200_000, 150_000);
        let busy = Snapshot {
            oldest_round: Some(cut_at),
            ..readable()
        };
        let (t, mut rig) = booted_over(now_s, vec![busy, readable()]);
        assert_runs_at(t, &mut rig, (cut_at + 24 * 3_600 + 1 - now_s) * 1000);
    }

    #[test_id(tabzv5f)]
    #[test]
    fn a_store_restart_for_an_activation_arms_its_page_for_just_past_the_activation_bound() {
        let activation = crate::watchers::Activation {
            sha: "abc".into(),
            since: 10_000,
        };
        let restarting = Snapshot {
            store_down: true,
            activation: Some(activation),
            why: "store down".into(),
            ..Snapshot::default()
        };
        let down = Snapshot {
            store_down: true,
            why: "store down".into(),
            ..Snapshot::default()
        };
        let (t, mut rig) = booted_over(10_050, vec![restarting, down]);
        assert_eq!(asked(&rig, WATCH_PUBLISH), 0);
        assert_runs_at(t, &mut rig, (ACTIVATION_S - 50 + 1) * 1000);
        assert_eq!(
            asked(&rig, WATCH_PUBLISH),
            1,
            "the restart outran its bound"
        );
    }
}
