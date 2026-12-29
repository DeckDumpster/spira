//! How long work has waited at each step, for the factory page: the store's dwell and the release
//! records, judged against the `SPIRA_TRANSITIONS_*` bounds. It raises nothing; the alerting rules
//! page.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use spira_config::process::cfg;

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
pub const WORKING_EDGE: &str = "WORKING→SUBMITTED";
pub const CUT_EDGE: &str = "SUBMITTED→IN_DELIVERY";
pub const PR_EDGE: &str = "SUBMITTED→LANDED";
pub const DELIVERY_EDGE: &str = "IN_DELIVERY→LANDED";
pub const ACTIVATION_EDGE: &str = "LANDED→ACTIVATED";
pub const ASK_EDGE: &str = "ASK→ANSWERED";
/// The edges judged, in the order `stalls` judges them.
pub const EDGES: [&str; 6] = [
    WORKING_EDGE,
    CUT_EDGE,
    PR_EDGE,
    DELIVERY_EDGE,
    ACTIVATION_EDGE,
    ASK_EDGE,
];
/// All repos together, as a scope.
pub const ALL: &str = "*";

/// The longest an edge may wait before it stalls: two hours.
pub const MAX_BOUND_S: u64 = 7_200;

/// The runtime task whose pulse (`spira_config::ticked`) says an edge's owner is acting on it.
const TASK_OWNERS: [(&str, &str); 4] = [
    (ASK_EDGE, "hold-sweep"),
    (WORKING_EDGE, "dead-holder-reclaim"),
    (CUT_EDGE, "batcher.local"),
    (ACTIVATION_EDGE, "batcher.local"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub working_min: u64,
    pub submit_bound_s: u64,
    pub cut_bound_s: u64,
    pub pr_bound_s: u64,
    pub deliver_bound_s: u64,
    pub activate_bound_s: u64,
    pub ask_bound_s: u64,
    pub release_repo: String,
    pub ships_release: bool,
    pub task_bound_s: u64,
    pub round_max_open: u64,
    pub releases: PathBuf,
    pub repo_map: PathBuf,
}

impl Config {
    /// The config each key's value `get` answers makes, refused naming the key whose value does
    /// not parse, or bounds that do not fit their owners.
    pub fn read(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Config, String> {
        let number = |key: &str| -> Result<u64, String> {
            let value = get(key)?;
            value
                .trim()
                .parse()
                .map_err(|e| format!("{key} = {value:?} does not parse: {e}"))
        };
        let cfg = Config {
            working_min: number("SPIRA_TRANSITIONS_WORKING_MIN")?,
            submit_bound_s: number("SPIRA_TRANSITIONS_SUBMIT_BOUND")?,
            cut_bound_s: number("SPIRA_TRANSITIONS_CUT_BOUND")?,
            pr_bound_s: number("SPIRA_TRANSITIONS_PR_BOUND")?,
            deliver_bound_s: number("SPIRA_TRANSITIONS_DELIVER_BOUND")?,
            activate_bound_s: number("SPIRA_TRANSITIONS_ACTIVATE_BOUND")?,
            ask_bound_s: number("SPIRA_TRANSITIONS_ASK_BOUND")?,
            release_repo: get("SPIRA_TRANSITIONS_RELEASE_REPO")?,
            ships_release: match get("SPIRA_HOME_REPO_SHIPS_RELEASE")?.trim() {
                "1" | "true" => true,
                "0" | "false" => false,
                o => {
                    return Err(format!(
                        "SPIRA_HOME_REPO_SHIPS_RELEASE = {o:?} is not a boolean"
                    ))
                }
            },
            task_bound_s: number("SPIRA_TRANSITIONS_TASK_BOUND")?,
            round_max_open: number("SPIRA_ROUND_MAX_OPEN")?,
            releases: get("SPIRA_RELEASES")?.into(),
            repo_map: get("SPIRA_REPO_MAP")?.into(),
        };
        cfg.bounds_fit_owners()?;
        Ok(cfg)
    }

    /// Every edge bound is at most `MAX_BOUND_S`, and each task-owned edge outlasts its owner's
    /// silence window: otherwise it would stall before a dead owner could be told from a slow one.
    fn bounds_fit_owners(&self) -> Result<(), String> {
        for edge in EDGES {
            let bound = self.bound(edge);
            if bound > MAX_BOUND_S {
                return Err(format!(
                    "the {edge} bound {bound}s exceeds the {MAX_BOUND_S}s ceiling"
                ));
            }
            if TASK_OWNERS.iter().any(|(e, _)| *e == edge) && bound <= self.task_bound_s {
                return Err(format!(
                    "the {edge} bound {bound}s must exceed SPIRA_TRANSITIONS_TASK_BOUND {}s",
                    self.task_bound_s
                ));
            }
        }
        Ok(())
    }

    /// How far back the dwell must be read to judge every bound: the longest, and ten minutes more.
    pub fn window_s(&self) -> u64 {
        EDGES
            .iter()
            .filter(|e| **e != ASK_EDGE)
            .map(|e| self.bound(e))
            .max()
            .unwrap_or(0)
            + 600
    }

    fn bound(&self, edge: &str) -> u64 {
        match edge {
            WORKING_EDGE => self.submit_bound_s,
            CUT_EDGE => self.cut_bound_s,
            PR_EDGE => self.pr_bound_s,
            DELIVERY_EDGE => self.deliver_bound_s,
            ACTIVATION_EDGE => self.activate_bound_s,
            _ => self.ask_bound_s,
        }
    }
}

/// The config the process's own keys make.
pub fn pinned() -> Result<Config, String> {
    Config::read(&|key| cfg(key))
}

/// One record waiting in a state, as `spira-lc dwell` answers it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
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
}

impl Bead {
    fn awaits_cut(&self) -> bool {
        matches!(self.state.as_str(), "SUBMITTED" | "CERTIFIED") && !self.held
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub readable: bool,
    /// Why the snapshot could not be read; empty when it was.
    pub why: String,
    /// The oldest time the dwell covered: a kind with no time is older than this.
    pub horizon: u64,
    pub beads: Vec<Bead>,
    /// Per repo, the newest `Claim`, `Submit`, `Cut` and `Delivered`, epoch seconds.
    pub last: BTreeMap<String, BTreeMap<String, u64>>,
    /// The newest release activation, counting the release `current` names from its publication.
    pub activated_at: Option<u64>,
    /// Per repo, the oldest landing no release in effect contains.
    pub landed_after: BTreeMap<String, u64>,
    /// Per repo, rounds in flight in any phase; `None` when they could not be counted.
    pub open_rounds: Option<BTreeMap<String, u64>>,
    /// Per `<edge>` or `<edge> <repo>`, when its owner last showed life, epoch seconds.
    pub beats: BTreeMap<String, Option<u64>>,
    /// Repos whose cut is paused by a standing `rounds-pace/<repo>/pause`.
    pub paused: BTreeSet<String>,
}

/// A snapshot that is not there: the store or the release records could not be read.
fn blind(why: &str) -> Snapshot {
    Snapshot {
        why: why.into(),
        ..Default::default()
    }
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
        .map(|b| Bead::deserialize(b).map_err(|e| format!("dwell bead unparsed: {e}")))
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
        horizon,
        beads,
        last,
        activated_at,
        landed_after,
        ..Default::default()
    })
}

/// Everything the observe reads from the run volume.
#[derive(Clone, Debug)]
pub struct RunFacts {
    pub releases: Result<Vec<release::machine::Release>, String>,
    /// The commit the release `current` names was built from.
    pub current: Option<String>,
    pub pace: Vec<(String, Option<String>)>,
}

impl RunFacts {
    pub fn read(run_dir: &Path, releases_dir: &Path) -> RunFacts {
        let current = release::manifest::Manifest::load(&releases_dir.join("current"))
            .ok()
            .map(|m| m.commit);
        RunFacts {
            releases: release::machine::all_with(&run_dir.join("release"), current.as_deref())
                .map_err(|e| e.to_string()),
            current,
            pace: read_pace(run_dir),
        }
    }
}

fn read_pace(run_dir: &Path) -> Vec<(String, Option<String>)> {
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

/// Whether `commit` is an ancestor of `release`, or why it could not be asked.
pub type Ancestor<'a> = &'a dyn Fn(&str, &str) -> Result<bool, String>;

/// The ancestry test against the checkout `repo` has in the repo map. A commit the checkout
/// does not know is an error, not "not contained".
pub fn repo_ancestor<'a>(
    repo_map: &'a Path,
    repo: &'a str,
) -> impl Fn(&str, &str) -> Result<bool, String> + 'a {
    move |commit, release| {
        let root = spira_config::repos::root_in_map(repo_map, repo)?;
        match task_kernel::git_read::git(
            Path::new(&root),
            &["merge-base", "--is-ancestor", commit, release],
        )? {
            (Some(0), _) => Ok(true),
            (Some(1), _) => Ok(false),
            (code, _) => Err(format!(
                "git merge-base --is-ancestor {commit} {release} exited {code:?}"
            )),
        }
    }
}

/// When the oldest landing in `landed` that no release in effect contains landed. Landings
/// with no commit, or with no release in effect, are judged by time; one whose ancestry
/// cannot be tested against any of them counts as unreleased, so the edge stalls.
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

/// The dwell `dwell(window, landed_after)` hands, with the release records as `facts` read them,
/// git on that dwell's landings and each edge owner's pulse. Anything unreadable, or no release
/// ever recorded, is BLIND rather than an empty table.
pub fn observe(
    facts: &RunFacts,
    release_repo: &str,
    dwell: &dyn Fn(u64, u64) -> Result<serde_json::Value, String>,
    ancestor: Ancestor,
    window_s: u64,
    scheduler: Option<&str>,
    now: u64,
) -> Snapshot {
    let releases = match &facts.releases {
        Ok(r) => r,
        Err(e) => return blind(&format!("release machine records: {e}")),
    };
    if releases.is_empty() {
        return blind("no release machine record under run/release/machine");
    }
    let current = facts.current.as_ref();
    let recorded = releases
        .iter()
        .flat_map(|r| r.events.iter().map(move |e| (r, e)))
        .filter(|(r, e)| match e.to {
            release::machine::ReleaseState::Activated => true,
            release::machine::ReleaseState::Published => current == Some(&r.sha),
            _ => false,
        })
        .map(|(_, e)| e.at)
        .max();
    let after = if current.is_some() {
        0
    } else {
        recorded.unwrap_or(0)
    };
    let d = match dwell(window_s, after) {
        Ok(d) => d,
        Err(e) => return blind(&format!("spira-lc dwell: {e}")),
    };
    let landed = d["landed_after"][release_repo]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let in_effect = releases_in_effect(releases, current);
    let landed_after = oldest_unreleased(landed, &in_effect, recorded, ancestor)
        .map(|at| (release_repo.to_string(), at))
        .into_iter()
        .collect();
    let mut snap = match snapshot_of(&d, recorded, landed_after) {
        Ok(snap) => snap,
        Err(e) => return blind(&e),
    };
    // A beat is now, less how far past due the task's owed wake is.
    let beat = |task: &str| {
        spira_config::ticked::overdue_secs(scheduler?, task, now.saturating_mul(1000))
            .map(|quiet| now.saturating_sub(quiet))
    };
    snap.beats = TASK_OWNERS
        .iter()
        .map(|(edge, task)| (edge.to_string(), beat(task)))
        .collect();
    let batcher = snap.beats.get(CUT_EDGE).copied().flatten();
    for (repo, pause) in &facts.pace {
        snap.beats.insert(format!("{CUT_EDGE} {repo}"), batcher);
        if pause.is_some() {
            snap.paused.insert(repo.clone());
        }
    }
    snap
}

/// Whether the owner of `edge` in `scope` showed life inside the window and is not paused: an
/// edge with no owner is never acting.
fn owner_acting(snap: &Snapshot, edge: &str, scope: &str, now: u64, cfg: &Config) -> bool {
    let beating = |repo: &str| {
        let paused = edge == CUT_EDGE && snap.paused.contains(repo);
        !paused
            && snap
                .beats
                .get(&format!("{edge} {repo}"))
                .or_else(|| snap.beats.get(edge))
                .is_some_and(|b| b.is_some_and(|b| now.saturating_sub(b) < cfg.task_bound_s))
    };
    if scope == ALL && edge == CUT_EDGE {
        let mut waiting = snap
            .beads
            .iter()
            .filter(|b| matches!(b.state.as_str(), "SUBMITTED" | "CERTIFIED"))
            .peekable();
        return waiting.peek().is_some() && waiting.all(|b| beating(&b.repo));
    }
    beating(scope)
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
fn dur(s: u64) -> String {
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
    now.saturating_sub(newest(snap, scope, kind).unwrap_or(snap.horizon)) >= bound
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

/// One stalled edge in one scope, with its evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stall {
    pub edge: &'static str,
    pub scope: String,
    pub evidence: String,
}

fn lasts(snap: &Snapshot, scope: &str) -> String {
    ["Claim", "Submit", "Cut", "Delivered"]
        .iter()
        .map(|k| {
            let at = newest(snap, scope, k)
                .map_or_else(|| format!("none since {}", stamp(snap.horizon)), stamp);
            format!("{k} {at}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn stamp(at: u64) -> String {
    watcher_pure::iso8601::stamp(at)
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
    format!(
        "{}; {waited} (bound {}); last: {}",
        held.join(", "),
        dur(bound),
        lasts(snap, scope)
    )
}

/// Whether `repo` has as many rounds open as the limit allows. A bead with no recorded repo
/// (`-`) waits behind any repo's full set, as it cannot be told apart.
fn round_slots_full(snap: &Snapshot, repo: &str, cfg: &Config) -> bool {
    let full = |n: &u64| *n > 0 && *n >= cfg.round_max_open;
    snap.open_rounds.as_ref().is_some_and(|open| {
        if repo == "-" {
            open.values().any(full)
        } else {
            open.get(repo).is_some_and(full)
        }
    })
}

/// The oldest bead in `scope` waiting for a cut that no full set of open rounds covers.
fn oldest_uncovered<'a>(snap: &'a Snapshot, scope: &str, cfg: &Config) -> Option<&'a Bead> {
    snap.beads
        .iter()
        .filter(|b| (scope == ALL || b.repo == scope) && b.awaits_cut())
        .filter(|b| !round_slots_full(snap, &b.repo, cfg))
        .min_by_key(|b| b.since)
}

fn cut_stall(snap: &Snapshot, scope: &str, now: u64, cfg: &Config) -> Option<String> {
    let bound = cfg.cut_bound_s;
    let b = oldest_uncovered(snap, scope, cfg)?;
    let waited = now.saturating_sub(b.since);
    if waited < bound || !quiet(snap, scope, "Delivered", now, bound) {
        return None;
    }
    let delivered = newest(snap, scope, "Delivered").map(|t| now.saturating_sub(t));
    let what = format!(
        "oldest uncovered waited {} (bound {}); no Delivered for {}",
        dur(waited),
        dur(bound),
        ago(delivered, snap, now)
    );
    let t = table(snap, scope, now);
    Some(format!(
        "{}, {}; {what}; last: {}; oldest uncovered: {} {} {}",
        row_text("SUBMITTED", &t["SUBMITTED"]),
        row_text("CERTIFIED", &t["CERTIFIED"]),
        lasts(snap, scope),
        b.id,
        b.state,
        dur(waited)
    ))
}

/// Every edge stalled in every scope of `snap` whose owner is not acting on it. The `*` scope
/// stands only for an edge no single repo is stalled on: work spread thinly across repos that,
/// together, has stopped moving.
pub fn stalls(snap: &Snapshot, now: u64, cfg: &Config) -> Vec<Stall> {
    let mut out = vec![];
    for scope in scopes(snap) {
        let t = table(snap, &scope, now);
        for edge in EDGES {
            let bound = cfg.bound(edge);
            let found = match edge {
                WORKING_EDGE => {
                    let start = members(snap, &scope, "WORKING").map(|(_, t)| t).min();
                    let wait = start.map_or(0, |s| {
                        now.saturating_sub(s.max(newest(snap, &scope, "Submit").unwrap_or(0)))
                    });
                    (t["WORKING"].count as u64 >= cfg.working_min.max(1) && wait >= bound).then(
                        || {
                            let waited = format!("no Submit while WORKING for {}", dur(wait));
                            evidence(snap, &scope, now, &["WORKING"], &waited, bound)
                        },
                    )
                }
                CUT_EDGE => cut_stall(snap, &scope, now, cfg),
                DELIVERY_EDGE => (t["IN_DELIVERY"].oldest >= bound
                    && quiet(snap, &scope, "Delivered", now, bound))
                .then(|| {
                    let delivered =
                        newest(snap, &scope, "Delivered").map(|t| now.saturating_sub(t));
                    let waited = format!("no Delivered for {}", ago(delivered, snap, now));
                    evidence(snap, &scope, now, &["IN_DELIVERY"], &waited, bound)
                }),
                ACTIVATION_EDGE if scope == cfg.release_repo && cfg.ships_release => snap
                    .landed_after
                    .get(&scope)
                    .copied()
                    .filter(|l| now.saturating_sub(*l) >= bound)
                    .map(|landed| {
                        let act = snap.activated_at.map_or("never".into(), stamp);
                        let delivered = newest(snap, &scope, "Delivered").map_or_else(
                            || format!("none since {}", stamp(snap.horizon)),
                            stamp,
                        );
                        format!(
                            "oldest landing not yet active {} ago at {} (bound {}); last activation {act}; last Delivered {delivered}",
                            dur(now.saturating_sub(landed)),
                            stamp(landed),
                            dur(bound)
                        )
                    }),
                ASK_EDGE => {
                    let ask = t["ASK"];
                    (ask.count > 0 && ask.oldest >= bound).then(|| {
                        let ids: Vec<&str> = members(snap, &scope, "ASK")
                            .filter(|(_, t)| now.saturating_sub(*t) >= bound)
                            .map(|(b, _)| b.id.as_str())
                            .collect();
                        format!(
                            "{}; {} held past {} unanswered: {}",
                            row_text("ASK", &ask),
                            ids.len(),
                            dur(bound),
                            ids.join(" ")
                        )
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

#[cfg(test)]
mod tests {
    use super::*;
    use release::machine::{Release, ReleaseEvent, ReleaseState};

    const NOW: u64 = 100_000;

    fn cfg_with(cut: &str) -> Result<Config, String> {
        Config::read(&|key| {
            Ok(match key {
                "SPIRA_TRANSITIONS_CUT_BOUND" => cut,
                "SPIRA_TRANSITIONS_RELEASE_REPO" => "rel",
                "SPIRA_HOME_REPO_SHIPS_RELEASE" => "1",
                "SPIRA_TRANSITIONS_TASK_BOUND" => "60",
                "SPIRA_ROUND_MAX_OPEN" => "2",
                "SPIRA_TRANSITIONS_WORKING_MIN" => "1",
                "SPIRA_RELEASES" | "SPIRA_REPO_MAP" => "nowhere",
                _ => "700",
            }
            .to_string())
        })
    }

    fn waiting() -> serde_json::Value {
        serde_json::json!({
            "horizon": 1_000,
            "last": {"r": {"Deliver": NOW - 2_000}},
            "beads": [{"id": "sp-a", "repo": "r", "state": "SUBMITTED", "since": NOW - 901, "tip": "t"}],
        })
    }

    fn edges(snap: &Snapshot, cfg: &Config) -> Vec<(&'static str, String)> {
        stalls(snap, NOW, cfg)
            .into_iter()
            .map(|s| (s.edge, s.scope))
            .collect()
    }

    #[test_id(t2w6qnc)]
    #[test]
    fn a_wait_is_tabled_and_stalls_past_its_bound_unless_rounds_or_the_owner_cover_it() {
        let cfg = cfg_with("900").unwrap();
        let mut snap = snapshot_of(&waiting(), None, BTreeMap::new()).unwrap();
        assert_eq!(
            row_text("SUBMITTED", &table(&snap, ALL, NOW)["SUBMITTED"]),
            "SUBMITTED 1 oldest 15m p50 15m p90 15m"
        );
        assert_eq!(edges(&snap, &cfg), [(CUT_EDGE, "r".to_string())]);
        assert_eq!(edges(&snap, &cfg_with("902").unwrap()), []);

        snap.open_rounds = Some(BTreeMap::from([("r".to_string(), 2)]));
        assert_eq!(edges(&snap, &cfg), []);

        snap.open_rounds = None;
        snap.beats.insert(CUT_EDGE.into(), Some(NOW - 1));
        assert_eq!(edges(&snap, &cfg), []);
        snap.paused.insert("r".into());
        assert_eq!(edges(&snap, &cfg), [(CUT_EDGE, "r".to_string())]);
    }

    #[test_id(t9xk3hd)]
    #[test]
    fn a_bound_that_does_not_fit_is_refused() {
        assert!(cfg_with("7201").unwrap_err().contains("ceiling"));
        assert!(cfg_with("60")
            .unwrap_err()
            .contains("SPIRA_TRANSITIONS_TASK_BOUND"));
    }

    #[test_id(t5rj8vw)]
    #[test]
    fn a_landing_no_release_in_effect_contains_is_owed_an_activation() {
        let release = Release {
            sha: "cur".into(),
            events: vec![ReleaseEvent {
                to: ReleaseState::Activated,
                reason: String::new(),
                at: 700,
                restarted: vec![],
                cause: None,
                ready: None,
                previous: None,
            }],
        };
        let facts = RunFacts {
            releases: Ok(vec![release]),
            current: Some("cur".into()),
            pace: vec![],
        };
        let dwell = |_: u64, after: u64| {
            assert_eq!(after, 0);
            let mut d = waiting();
            d["landed_after"] = serde_json::json!({"rel": [{"at": 800, "commit": "in"}, {"at": 900, "commit": "out"}]});
            Ok(d)
        };
        let ancestor = |commit: &str, _: &str| Ok(commit == "in");
        let snap = observe(&facts, "rel", &dwell, &ancestor, 1_500, None, NOW);
        assert_eq!(
            snap.landed_after,
            BTreeMap::from([("rel".to_string(), 900)])
        );
        assert_eq!(snap.activated_at, Some(700));

        let none = RunFacts {
            releases: Ok(vec![]),
            ..facts
        };
        let snap = observe(&none, "rel", &dwell, &ancestor, 1_500, None, NOW);
        assert!(!snap.readable && snap.why.contains("no release machine record"));
    }
}
