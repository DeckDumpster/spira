//! What the alert watchers ask of the world: the throughput and transitions observes, the ship
//! head and the round records. [`Alerted`] is the configured [`World`] with the state only they keep.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use task_kernel::world::{
    map_rows, run_within_noting, strings, ObserveTime, World,
};

use crate::halt::read_halt;
use crate::watch_throughput::{
    waited_s, LastLanding, Records, RepoLanding, RepoRounds, Snapshot as ThroughputSnapshot,
    Unlanded, Waiting,
};
use crate::watch_throughput as wtp;

/// The work plane's halt as the throughput decider reads it.
pub fn halt_of(h: &crate::halt::Halt) -> wtp::Halt {
    wtp::Halt {
        since: h.since,
        why: h.why.clone(),
    }
}

/// A store maintenance as the throughput decider reads it, with whether its owner lives.
pub fn maintenance_of(m: &spira_world::freeze::Maintenance, owner_alive: bool) -> wtp::Maintenance {
    wtp::Maintenance {
        owner: m.owner.clone(),
        why: m.why.clone(),
        since: m.since,
        pid: m.pid,
        owner_alive,
    }
}

/// The world as the alert observes read it, with the run-volume reads they hold between passes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Alerted {
    pub world: World,
    pub run_volume: RunVolume,
}

impl Alerted {
    pub fn new(world: World) -> Alerted {
        Alerted {
            world,
            run_volume: RunVolume::default(),
        }
    }

    fn within(&self, observe_bound: (std::time::Instant, std::time::Duration)) -> Alerted {
        Alerted {
            world: World {
                observe_bound: Some(observe_bound),
                ..self.world.clone()
            },
            run_volume: self.run_volume.clone(),
        }
    }
}

impl Deref for Alerted {
    type Target = World;

    fn deref(&self) -> &World {
        &self.world
    }
}

type RunVolumeRead = Arc<
    dyn Fn(&Path, &Path) -> crate::watch_transitions::RunFacts
        + Send
        + Sync
        + std::panic::RefUnwindSafe,
>;

/// How long the observe waits for its run-volume reads before it goes on with what the last ones found.
const RUN_VOLUME_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Default)]
struct Last {
    facts: Option<crate::watch_transitions::RunFacts>,
    began: u64,
    reading: bool,
}

#[derive(Clone, Default)]
pub struct RunVolume {
    last: Arc<Mutex<Last>>,
    /// The read itself; `None` reads the files. A test holds it.
    pub read: Option<RunVolumeRead>,
}

impl std::fmt::Debug for RunVolume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RunVolume")
    }
}

impl PartialEq for RunVolume {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for RunVolume {}

impl RunVolume {
    /// A fresh read when the volume answers within `RUN_VOLUME_WAIT`, else the last one that did.
    /// One read is in flight at a time, so a stuck volume holds one thread, and a read that began
    /// before the held one is dropped. Only the very first read has nothing to fall back on.
    fn facts(
        &self,
        run_dir: &Path,
        releases: &Path,
    ) -> crate::watch_transitions::RunFacts {
        let (tx, rx) = std::sync::mpsc::channel();
        let began = {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            if last.reading {
                None
            } else {
                last.reading = true;
                Some(wall_ms())
            }
        };
        match began {
            Some(began) => {
                let (last, read, run_dir, releases) = (
                    Arc::clone(&self.last),
                    self.read.clone(),
                    run_dir.to_path_buf(),
                    releases.to_path_buf(),
                );
                std::thread::spawn(move || {
                    let facts = match read {
                        Some(read) => read(&run_dir, &releases),
                        None => {
                            crate::watch_transitions::RunFacts::read(&run_dir, &releases)
                        }
                    };
                    let mut held = last.lock().unwrap_or_else(|e| e.into_inner());
                    held.reading = false;
                    if held.facts.is_none() || began >= held.began {
                        held.facts = Some(facts.clone());
                        held.began = began;
                    }
                    let _ = tx.send(facts);
                });
            }
            None => drop(tx),
        }
        match rx.recv_timeout(RUN_VOLUME_WAIT) {
            Ok(fresh) => fresh,
            Err(_) => self.last().unwrap_or_else(|| rx.recv().unwrap_or_default()),
        }
    }

    fn last(&self) -> Option<crate::watch_transitions::RunFacts> {
        self.last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .facts
            .clone()
    }
}

pub fn held_key(key: impl FnOnce(&mut cockpit_collect::probes::inputs::Inputs)) -> u64 {
    let mut inputs = cockpit_collect::probes::inputs::Inputs::bare();
    key(&mut inputs);
    inputs.key(0).digest
}

/// `read`, held process-wide under the `key` of the inputs it reads and anchored at `anchor`.
pub fn held_on<T: Clone + Send + 'static>(
    question: &str,
    anchor: &Path,
    key: impl FnOnce(&mut cockpit_collect::probes::inputs::Inputs),
    read: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    spira_config::git_refs::held(anchor, question, &held_key(key).to_string(), read)
}

/// The ancestry test against the checkout `repo` has in the repo map. A commit the checkout
/// does not know is an error, not "not contained".
pub fn repo_ancestor<'a>(
    repo_map: &'a std::path::Path,
    repo: &'a str,
) -> impl Fn(&str, &str) -> Result<bool, String> + 'a {
    move |commit, release| ancestor_in(&crate::watch_transitions::repo_root(repo_map, repo)?, commit, release)
}

/// `git merge-base --is-ancestor commit of` in the checkout at `root`.
pub fn ancestor_in(root: &str, commit: &str, of: &str) -> Result<bool, String> {
    match task_kernel::git_read::git(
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


#[derive(serde::Deserialize)]
struct ThroughputParams {
    now: u64,
    abandon_window_s: u64,
    /// Absent reads as 0, which dates every repo's oldest from history.
    #[serde(default)]
    stall_s: u64,
}

/// The phase an observe is in and how long each finished one took, seconds, as gauge names.
#[derive(Clone)]
struct Phases {
    current: &'static str,
    since: std::time::Instant,
    done: Vec<(&'static str, f64)>,
    detail: String,
    before_start: Option<f64>,
    asked_at_ms: u64,
    call_from: Option<std::time::Instant>,
    call_to: Option<std::time::Instant>,
    time: ObserveTime,
}

impl Phases {
    fn new(time: &ObserveTime) -> Self {
        Phases {
            current: "start",
            since: time.now(),
            done: vec![],
            detail: String::new(),
            before_start: None,
            asked_at_ms: 0,
            call_from: None,
            call_to: None,
            time: time.clone(),
        }
    }

    fn elapsed(&self) -> std::time::Duration {
        self.time.since(self.since)
    }

    fn enter(&mut self, next: &'static str) {
        let name = match self.current {
            "scheduler" => "spira_observe_phase_seconds_scheduler",
            "dwell" => "spira_observe_phase_seconds_dwell",
            "blocked" => "spira_observe_phase_seconds_blocked",
            "open_rounds" => "spira_observe_phase_seconds_open_rounds",
            "mark_landed" => "spira_observe_phase_seconds_mark_landed",
            "mark_gated" => "spira_observe_phase_seconds_mark_gated",
            _ => "",
        };
        if !name.is_empty() {
            self.done.push((name, self.elapsed().as_secs_f64()));
        }
        self.current = next;
        self.since = self.time.now();
        self.call_from = None;
        self.call_to = None;
    }

    fn dwell_parts(&self) -> Option<crate::watch_transitions::DwellParts> {
        let into = |at: Option<std::time::Instant>| {
            at.map(|t| t.saturating_duration_since(self.since).as_secs_f64())
        };
        (self.current == "dwell").then(|| {
            crate::watch_transitions::DwellParts::of(
                self.elapsed().as_secs_f64(),
                into(self.call_from),
                into(self.call_to),
            )
        })
    }
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// How long before the engine's own deadline a still-running observe pushes what it has, so the reading is not later than the page.
const ENGINE_MARGIN_MS: u64 = 1_000;

/// How long the observe's worker is awaited past the bound, so a store read that gives up on the bound names itself before the worker is abandoned.
const PHASE_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

fn to_json(s: &ThroughputSnapshot) -> Result<String, String> {
    serde_json::to_string(s).map_err(|e| e.to_string())
}

fn prerequisite_states(rows: &[Value]) -> BTreeMap<String, String> {
    rows.iter()
        .filter_map(|r| {
            Some((
                r["bead_id"].as_str()?.to_string(),
                crate::dependency::prerequisite_state(
                    r["state"].as_str()?,
                    !strings(&r["holds"]).is_empty(),
                ),
            ))
        })
        .collect()
}

/// The distinct bead ids (`<prefix>-<word>`) named in commit subjects.
pub fn bead_ids(subjects: &str, prefix: &str) -> BTreeSet<String> {
    let lead = format!("{prefix}-");
    subjects
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
        .filter(|w| {
            w.starts_with(&lead)
                && w.len() > lead.len()
                && w[lead.len()..]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.')
        })
        .map(|w| w.trim_end_matches('.').to_string())
        .collect()
}

fn round_unended(state: &str) -> bool {
    !matches!(state, "LANDED" | "SETTLED" | "ABANDONED" | "DISCARDED")
}

/// Per repo, batches short of a terminal state in any phase; a row naming no repo is skipped.
pub fn open_rounds_by_repo(batches: &[Value]) -> BTreeMap<String, u64> {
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

/// Per repo: rounds cut over the batch rows' day, how each ended, and how many ended inside
/// `recent_s` (by the batch's last applied event, not by when it was cut).
pub fn round_counts(batches: &[Value], now: u64, recent_s: u64) -> Vec<RepoRounds> {
    let mut by: BTreeMap<String, RepoRounds> = BTreeMap::new();
    for b in batches {
        let Some(repo) = b["repo"].as_str() else {
            continue;
        };
        let r = by.entry(repo.to_string()).or_insert_with(|| RepoRounds {
            repo: repo.to_string(),
            ..Default::default()
        });
        let recent = b["last_at"]
            .as_i64()
            .is_some_and(|t| now.saturating_sub(t.max(0) as u64) <= recent_s);
        r.cut += 1;
        r.green_runs += b["passes"].as_array().map_or(0, |p| {
            p.iter().filter(|p| p["verdict"] == "green").count() as u64
        });
        match b["state"].as_str() {
            Some("ABANDONED") => {
                r.abandoned += 1;
                r.abandoned_recent += u64::from(recent);
            }
            Some("LANDED" | "SETTLED") => {
                r.landed += 1;
                r.landed_recent += u64::from(recent);
            }
            _ => {}
        }
    }
    by.into_values().collect()
}

/// A round's merge commits carry its cut time, so the lifecycle's LANDED time is when the ref
/// moved. A repo with no LANDED round in the window keeps the ref's commit time.
pub fn stamp_landings(landings: &mut [RepoLanding], batches: &[Value]) {
    for l in landings {
        let landed = batches
            .iter()
            .filter(|b| b["repo"].as_str() == Some(l.repo.as_str()) && b["state"] == "LANDED")
            .filter_map(|b| b["last_at"].as_i64())
            .map(|t| t.max(0) as u64)
            .max();
        if let Some(t) = landed {
            l.last_landing = t;
        }
    }
}

/// Each repo's waiting count, its oldest dated waiting bead, and the first with a null `since`.
pub fn stamp_waiting(landings: &mut [RepoLanding], rows: &[Value]) {
    for l in landings {
        let mine: Vec<Waiting> = rows
            .iter()
            .filter(|r| r["repo"].as_str() == Some(l.repo.as_str()))
            .map(|r| Waiting {
                bead: r["bead_id"].as_str().unwrap_or_default().to_string(),
                since: as_u64(&r["since"]),
            })
            .collect();
        l.waiting = mine.len() as u64;
        l.beads = mine.iter().map(|w| w.bead.clone()).collect();
        l.undated = mine
            .iter()
            .find(|w| w.since.is_none())
            .map(|w| w.bead.clone());
        l.oldest = mine
            .into_iter()
            .filter(|w| w.since.is_some())
            .min_by_key(|w| w.since);
    }
}

/// Rounds that passed CI and sit in a state short of landed, with the seconds since their last event.
pub fn unlanded_rounds(batches: &[Value], now: u64) -> Vec<Unlanded> {
    batches
        .iter()
        .filter_map(|b| {
            let state = b["state"].as_str().filter(|s| *s == "GREEN")?;
            let last = b["last_at"].as_i64()?.max(0) as u64;
            Some(Unlanded {
                repo: b["repo"].as_str()?.to_string(),
                batch: b["batch_id"].as_str()?.to_string(),
                state: state.to_string(),
                age_s: now.saturating_sub(last),
            })
        })
        .collect()
}

/// When a bead's `history` last shows a hold lifted: the newest applied event that removes one
/// without changing the bead's state.
fn hold_released_at(history: &str) -> Result<Option<u64>, String> {
    let rows: Vec<Value> = serde_json::from_str(history).map_err(|e| e.to_string())?;
    let lifts = |r: &&Value| {
        r["applied"] == true
            && matches!(
                r["event"].as_str(),
                Some("Unhold" | "Reply" | "AskWithdrawn")
            )
    };
    Ok(rows
        .iter()
        .filter(lifts)
        .filter_map(|r| as_u64(&r["at"]))
        .max())
}

/// A row sent back to its builder (REWORK) or whose delivery has exited awaits rework, not landing.
fn awaits_rework(r: &Value) -> bool {
    r["state"] == "REWORK" || r["delivery"] == "EXITED"
}

/// A provisional round member parked behind an unlanded or unapproved prerequisite: deliberate, not a stall.
fn parked_provisional(r: &Value) -> bool {
    r["reason"] == lifecycle::bead::DELIVERED_CERTIFIES_NOTHING
}

fn as_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}


impl Alerted {
    fn open_rounds(&self) -> Option<BTreeMap<String, u64>> {
        Some(open_rounds_by_repo(
            self.lc_json(&["list", "--batches"]).ok()?.as_array()?,
        ))
    }

    /// The rows waiting to land: SUBMITTED, CERTIFIED and IN_DELIVERY.
    pub fn waiting_rows(&self) -> Result<Value, String> {
        Ok(Value::Array(
            self.live_rows()?
                .into_iter()
                .filter(|r| r["state"] != "WORKING")
                .collect(),
        ))
    }

    /// The rows in a live state (`dependency::LIVE`): one read for the waiting beads and the blockers' states.
    fn live_rows(&self) -> Result<Vec<Value>, String> {
        self.listed_rows(&[
            "list",
            "--state",
            &crate::dependency::LIVE.join(","),
        ])
    }

    fn listed_rows(&self, argv: &[&str]) -> Result<Vec<Value>, String> {
        let rows: Value =
            serde_json::from_str(&self.lc_listed(argv)?).map_err(|e| e.to_string())?;
        Ok(rows.as_array().cloned().unwrap_or_default())
    }

    /// The day's landings and rounds for `watch.throughput`: per repo, the beads landed on its
    /// landing ref by hour and the beads waiting to land, and every repo's rounds from the batch rows.
    pub fn throughput_snapshot(&self, input: &str) -> Result<String, String> {
        let bounded = self.within((self.time.now(), crate::watch_throughput::STORE_BOUND));
        bounded.throughput_observed(input)
    }

    fn throughput_observed(&self, input: &str) -> Result<String, String> {
        let p: ThroughputParams =
            serde_json::from_str(input).map_err(|e| format!("throughput params unparsed: {e}"))?;
        let day = 24 * 3600;
        let halt = held_on(
            "throughput halt",
            &self.run_dir,
            |i| i.file(&self.run_dir.join("world.halted")),
            || Ok(read_halt(&self.run_dir)),
        )
        .unwrap_or_default()
        .map(|h| halt_of(&h));
        let releases = held_on(
            "throughput releases",
            &self.run_dir,
            |i| i.tree(&self.run_dir.join("release/machine"), 1),
            || Ok(release::machine::all(&self.run_dir.join("release")).ok()),
        )
        .ok()
        .flatten();
        let activated_at = releases
            .as_deref()
            .and_then(crate::activation::last_activation_in);
        let activation = releases
            .as_deref()
            .and_then(crate::activation::current_activation_in)
            .map(|a| wtp::Activation {
                sha: a.sha,
                since: a.since,
            });
        let maintenance = held_on(
            "throughput maintenance",
            &self.run_dir,
            |i| i.file(&spira_world::freeze::maintenance_path(&self.run_dir)),
            || Ok(spira_world::freeze::read_maintenance(&self.run_dir)),
        )
        .unwrap_or_default()
        .map(|m| maintenance_of(&m, spira_world::freeze::owner_alive(&m)));
        let blind = |why: String| ThroughputSnapshot {
            readable: false,
            halt: halt.clone(),
            activated_at,
            maintenance: maintenance.clone(),
            why,
            ..Default::default()
        };
        // Only a store read can fail because an activation is restarting the store.
        let store_down = |why: String| ThroughputSnapshot {
            store_down: true,
            activation: activation.clone(),
            ..blind(why)
        };
        let prefix = match held_on(
            "throughput id prefix",
            &self.run_dir,
            |i| i.config(),
            || spira_config::process::cfg("SPIRA_ID_PREFIX"),
        ) {
            Ok(p) => p,
            Err(e) => return to_json(&blind(format!("SPIRA_ID_PREFIX: {e}"))),
        };
        let mut landings = match self.landed_on_refs(p.now, &prefix) {
            Ok(l) => l,
            Err(e) => return to_json(&blind(format!("landings: {e}"))),
        };
        let live = match self.live_rows() {
            Ok(w) => w,
            Err(e) => return to_json(&store_down(format!("waiting rows: {e}"))),
        };
        let mut states = prerequisite_states(&live);
        let blocked = crate::dependency::store_blocks(&live);
        // No batcher cuts a held bead; it stays in `states` as a held prerequisite.
        let mut waiting: Vec<Value> = live
            .into_iter()
            .filter(|r| {
                r["state"] != "WORKING"
                    && strings(&r["holds"]).is_empty()
                    && !awaits_rework(r)
                    && !parked_provisional(r)
            })
            .collect();
        let idle: BTreeSet<&str> = waiting
            .iter()
            .filter_map(|r| blocked.get(r["bead_id"].as_str()?))
            .filter(|dep| !states.contains_key(*dep))
            .map(String::as_str)
            .collect();
        if !idle.is_empty() {
            match self.listed_rows(&[
                "list",
                "--ids",
                &idle.into_iter().collect::<Vec<_>>().join(","),
            ]) {
                // BDQ_READ_CONSIDERED="LcClient is the spira-lc door; no bdq"
                Ok(rows) => states.extend(prerequisite_states(&rows)),
                Err(e) => return to_json(&store_down(format!("prerequisite rows: {e}"))),
            }
        }
        let batches = match self.lc_json(&["list", "--batches", "--window", &day.to_string()]) {
            Ok(b) => b,
            Err(e) => return to_json(&store_down(format!("batches: {e}"))),
        };
        let Some(rows) = batches.as_array() else {
            return to_json(&store_down("batches: not a list".into()));
        };
        stamp_landings(&mut landings, rows);
        if let Err(e) = self.stamp_cuttable_waits(&mut landings, &mut waiting, p.now, p.stall_s) {
            return to_json(&store_down(format!("hold releases: {e}")));
        }
        let batches = batches.as_array().map(Vec::as_slice).unwrap_or_default();
        let repos = round_counts(batches, p.now, p.abandon_window_s);
        let unlanded = unlanded_rounds(batches, p.now);
        let parts = self.round_record_partition();
        let records = Records {
            clear: parts
                .clear
                .iter()
                .map(|f| f.display().to_string())
                .collect(),
            held: parts.held,
        };
        let at_of = |b: &Value| b["last_at"].as_i64().map(|t| t.max(0) as u64);
        let oldest_round = batches.iter().filter_map(at_of).min();
        let in_window = |b: &&Value| {
            matches!(
                b["state"].as_str(),
                Some("ABANDONED" | "LANDED" | "SETTLED")
            ) && at_of(b).is_some_and(|t| p.now.saturating_sub(t) <= p.abandon_window_s)
        };
        let oldest_recent_round = batches.iter().filter(in_window).filter_map(at_of).min();
        to_json(&ThroughputSnapshot {
            readable: true,
            landings,
            repos,
            unlanded,
            records,
            halt,
            activated_at,
            states,
            blocked,
            oldest_round,
            oldest_recent_round,
            ..Default::default()
        })
    }

    /// [`stamp_waiting`], with a wait counted from the bead's last hold release when that is later
    /// than its `since`: lifting a hold restamps nothing on the row. History is read only for a bead
    /// that would otherwise stall its repo, until each such repo's oldest has been dated.
    fn stamp_cuttable_waits(
        &self,
        landings: &mut [RepoLanding],
        waiting: &mut [Value],
        now: u64,
        stall_s: u64,
    ) -> Result<(), String> {
        let mut dated = BTreeSet::new();
        loop {
            stamp_waiting(landings, waiting);
            let stalled = landings
                .iter()
                .filter(|l| waited_s(l, now * 1000).is_some_and(|w| w >= stall_s));
            let Some(bead) = stalled
                .filter_map(|l| l.oldest.as_ref())
                .map(|o| o.bead.clone())
                .find(|b| !dated.contains(b))
            else {
                return Ok(());
            };
            let history = self.lc_named(&["history", &bead, "--machine", "bead"])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
            let released =
                hold_released_at(&history).map_err(|e| format!("history {bead}: {e}"))?;
            if let Some(row) = waiting.iter_mut().find(|r| r["bead_id"] == bead.as_str()) {
                row["since"] = as_u64(&row["since"]).max(released).into();
            }
            dated.insert(bead);
        }
    }

    /// A git re-read is spent only while less than half the observe bound is gone, so the store
    /// reads after it keep the time they need to answer inside the deadline.
    fn has_time_to_reread(&self) -> bool {
        self.observe_bound
            .is_none_or(|(began, total)| self.time.since(began) < total / 2)
    }

    /// The beads landed over the 24 h ending `now`, per registered repo, read from its landing ref
    /// as `spira_landref` resolves it (the map row's `base`, else the remote's default; never the
    /// lane name): by hour of the last commit naming each bead, the oldest hour first, and the
    /// time of the last such commit. A repo whose ref cannot be resolved or read is an error.
    pub fn landed_on_refs(&self, now: u64, prefix: &str) -> Result<Vec<RepoLanding>, String> {
        let day = 24 * 3600;
        let map_key = held_key(|i| i.file(&self.repo_map));
        let map = held_on(
            "throughput map",
            &self.repo_map,
            |i| i.file(&self.repo_map),
            || {
                fs::read_to_string(&self.repo_map)
                    .map_err(|e| format!("{}: {e}", self.repo_map.display()))
            },
        )?;
        let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), self.home_repo.clone())]);
        let mut reg = spira_config::repos::Registry::new(Some(&map), &env, Path::new(""));
        if let Some(git) = &self.git_bin {
            reg = reg.with_git(git.clone());
        }
        let from = now.saturating_sub(day);
        let since = format!("--since=@{from}");
        let mut out = vec![];
        for row in map_rows(&map) {
            let root = Path::new(&row.path);
            let resolve = || -> Result<(String, Option<String>), String> {
                let land = spira_config::repos::landref_explained(&reg, &row.name)
                    .or_else(|e| {
                        if self.has_time_to_reread() {
                            spira_config::repos::landref_explained(&reg, &row.name)
                        } else {
                            Err(e)
                        }
                    })
                    .map_err(|why| format!("{}: no landing ref resolves: {why}", row.name))?;
                let tip = spira_config::git_refs::sha_of(root, &land);
                Ok((land, tip))
            };
            let (land, tip) = match spira_config::git_refs::refs_digest(root) {
                Some(refs) => spira_config::git_refs::held(
                    root,
                    "throughput landref",
                    &format!("{refs}:{map_key}"),
                    resolve,
                )?,
                None => resolve()?,
            };
            let git = self.git_bin.as_deref().unwrap_or(Path::new("git"));
            let log_args = ["log", land.as_str(), &since, "--format=%ct %H %s"];
            let read = || -> Result<Vec<(u64, String, String)>, String> {
                let log = task_kernel::git_read::git_ok_with(git, Path::new(&row.path), &log_args)
                    .or_else(|e| {
                        if self.has_time_to_reread() {
                            task_kernel::git_read::git_ok_with(git, Path::new(&row.path), &log_args)
                        } else {
                            Err(e)
                        }
                    })
                    .map_err(|e| format!("{}: git log {land} in {}: {e}", row.name, row.path))?;
                Ok(String::from_utf8_lossy(&log)
                    .lines()
                    .filter_map(|l| {
                        let (at, rest) = l.split_once(' ')?;
                        let (commit, subject) = rest.split_once(' ')?;
                        Some((
                            at.parse::<u64>().ok()?,
                            commit.to_string(),
                            subject.to_string(),
                        ))
                    })
                    .collect())
            };
            let rows = match tip {
                Some(tip) => spira_config::git_refs::held(
                    Path::new(&row.path),
                    &format!("landed {land}"),
                    &tip,
                    read,
                )?,
                None => read()?,
            };
            let mut landed: BTreeMap<String, u64> = BTreeMap::new();
            let mut last: Option<LastLanding> = None;
            for (at, commit, subject) in rows.iter().filter(|(at, _, _)| *at >= from) {
                let at = *at;
                for id in bead_ids(subject, prefix) {
                    if last.as_ref().is_none_or(|l| at > l.at) {
                        last = Some(LastLanding {
                            commit: commit.clone(),
                            bead: id.clone(),
                            landref: land.clone(),
                            at,
                        });
                    }
                    let t = landed.entry(id).or_insert(at);
                    *t = (*t).max(at);
                }
            }
            let mut hourly = vec![0u64; 24];
            for at in landed.values() {
                if let Some(age) = now.checked_sub(*at).filter(|a| *a < day) {
                    hourly[(23 - age / 3600) as usize] += 1;
                }
            }
            out.push(RepoLanding {
                repo: row.name,
                hourly,
                last_landing: landed.values().copied().max().unwrap_or(0),
                waiting: 0,
                oldest: None,
                undated: None,
                beads: vec![],
                last,
            });
        }
        Ok(out)
    }

    /// The waits at every lifecycle state for `watch.transitions`: `spira-lc dwell` over the
    /// control store, and the newest activation among the release machine records. Anything
    /// unreadable, or no release ever recorded, answers BLIND rather than an empty table.
    pub fn transitions_snapshot(&self, input: &str) -> Result<String, String> {
        let bounded = self.within((self.time.now(), crate::watch_transitions::STORE_BOUND));
        bounded.transitions_observed(input)
    }

    fn transitions_observed(&self, input: &str) -> Result<String, String> {
        self.transitions_phased(input, Arc::new(|_| {}))
    }

    /// Every phase of the observe runs on a worker the caller waits for only what is left of the
    /// bound, so a phase that hangs is a BLIND snapshot naming it. `enter` is called as each phase begins.
    fn transitions_phased(
        &self,
        input: &str,
        enter: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Result<String, String> {
        let progress = Arc::new(Mutex::new(Phases::new(&self.time)));
        let Some((began, total)) = self.observe_bound else {
            return self.transitions_phases(input, &progress, &*enter);
        };
        let asked_at_ms = serde_json::from_str::<serde_json::Value>(input)
            .ok()
            .and_then(|v| v["asked_at_ms"].as_u64())
            .unwrap_or(0);
        let (world, text, track) = (self.clone(), input.to_string(), Arc::clone(&progress));
        let left = total.saturating_sub(self.time.since(began)) + PHASE_GRACE;
        let engine_deadline = (asked_at_ms > 0).then(|| {
            std::time::Duration::from_millis(
                (asked_at_ms + crate::watch_transitions::DEADLINE_MS)
                    .saturating_sub(ENGINE_MARGIN_MS)
                    .saturating_sub(wall_ms()),
            )
        });
        let pushed_early = std::sync::atomic::AtomicBool::new(false);
        let answered = run_within_noting(
            &self.time,
            left,
            engine_deadline,
            move || world.transitions_phases(&text, &track, &*enter),
            || {
                let seen = progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
                self.push_phase_durations(&seen, self.time.since(began), true);
                pushed_early.store(true, std::sync::atomic::Ordering::SeqCst);
            },
        );
        let phases = progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if answered.is_some() || !pushed_early.load(std::sync::atomic::Ordering::SeqCst) {
            self.push_phase_durations(&phases, self.time.since(began), answered.is_none());
        }
        answered.unwrap_or_else(|| {
            use crate::watch_transitions as wt;
            let parts = phases.dwell_parts();
            let (part, store) = wt::open_part(phases.current, &phases.detail, parts.as_ref());
            let open = phases.elapsed().as_secs_f64();
            let seen = match &parts {
                Some(p) => format!("open {open:.2} s; {}", p.describe()),
                None => format!("open {open:.2} s"),
            };
            let waited = phases.before_start.map_or(String::new(), |b| format!(", the request waited {b:.2} s before the worker started"));
            let why = if store {
                format!("store unavailable: the {} phase of the observe ({part}) had not answered in its bound of {} s ({seen}{waited})", phases.current, total.as_secs())
            } else {
                format!("{part} had not answered in its bound of {} s (the {} phase; {seen}{waited})", total.as_secs(), phases.current)
            };
            let seen = self.run_volume.last().unwrap_or_default();
            let blind = crate::watch_transitions::Snapshot { not_store: !store, activated_at: seen.last_activation(), activation: seen.current_activation(), maintenance: seen.maintenance.clone(), halt: seen.halt.clone(), ..crate::watch_transitions::blind(&why) };
            serde_json::to_string(&blind).map_err(|e| e.to_string())
        })
    }

    fn push_phase_durations(&self, phases: &Phases, bounded: std::time::Duration, timed_out: bool) {
        let mut points: Vec<spira_otel::metrics::Point> = phases
            .done
            .iter()
            .map(|(name, secs)| spira_otel::metrics::Point::Gauge { name, value: *secs })
            .collect();
        if let Some(before) = phases.before_start {
            points.push(spira_otel::metrics::Point::Gauge {
                name: "spira_observe_phase_seconds_before_start",
                value: before,
            });
            let asked_for = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64)
                .saturating_sub(phases.asked_at_ms) as f64
                / 1000.0;
            points.push(spira_otel::metrics::Point::Gauge {
                name: "spira_observe_phase_seconds_outside_bound",
                value: (asked_for - bounded.as_secs_f64()).max(0.0),
            });
        }
        points.push(spira_otel::metrics::Point::Gauge {
            name: "spira_observe_phase_seconds_open",
            value: phases.elapsed().as_secs_f64(),
        });
        if let Some(parts) = phases.dwell_parts().filter(|_| timed_out) {
            points.push(spira_otel::metrics::Point::Gauge {
                name: "spira_observe_phase_seconds_dwell_run_volume",
                value: parts.run_volume,
            });
            points.push(spira_otel::metrics::Point::Gauge {
                name: "spira_observe_phase_seconds_dwell_answer",
                value: parts.answer,
            });
            points.push(spira_otel::metrics::Point::Gauge {
                name: "spira_observe_phase_seconds_dwell_other",
                value: parts.other,
            });
        }
        let sink = spira_otel::metrics::MetricsSink::for_component(
            self.metrics_endpoint.as_deref(),
            "spira-runtime",
        );
        let open = phases.current;
        std::thread::spawn(move || {
            sink.push(
                &points,
                &[
                    ("component", "spira-runtime"),
                    ("operation", "watch.transitions"),
                    ("open_phase", open),
                ],
            )
        });
    }

    fn transitions_phases(
        &self,
        input: &str,
        progress: &Mutex<Phases>,
        enter: &dyn Fn(&str),
    ) -> Result<String, String> {
        use crate::watch_transitions as wt;
        #[derive(serde::Deserialize)]
        struct P {
            window_s: u64,
            certify_par: u64,
            releases: PathBuf,
            release_repo: String,
            #[serde(default)]
            asked_at_ms: u64,
        }
        let p: P =
            serde_json::from_str(input).map_err(|e| format!("transitions params unparsed: {e}"))?;
        let began_ms = wall_ms();
        if p.asked_at_ms > 0 {
            let mut seen = progress.lock().unwrap_or_else(|e| e.into_inner());
            seen.before_start = Some(began_ms.saturating_sub(p.asked_at_ms) as f64 / 1000.0);
            seen.asked_at_ms = p.asked_at_ms;
        }
        let marker = self.run_dir.join(wt::PHASE_MARKER);
        let (marks, written) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            for text in written {
                let scratch = marker.with_extension("tmp");
                if fs::write(&scratch, text).is_ok() {
                    let _ = fs::rename(&scratch, &marker);
                }
            }
        });
        let mark = |name: &str, repo: &str, at: &str| {
            let _ = marks.send(format!("{began_ms} {name} {repo} {at}"));
        };
        let dwell_since = std::cell::Cell::new(0u64);
        let phase = |name: &'static str| {
            progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .enter(name);
            let since = wall_ms();
            dwell_since.set(since);
            mark(name, "", &format!("since={since}"));
            enter(name);
        };
        let ancestor = repo_ancestor(&self.repo_map, &p.release_repo);
        phase("scheduler");
        let scheduler = spira_config::ticked::status_at(&self.control_socket).ok();
        phase("dwell");
        let facts = self.run_volume.facts(&self.run_dir, &p.releases);
        let mut snap = wt::observe(
            &facts,
            &p.release_repo,
            &|argv| {
                let called = wall_ms();
                let since = dwell_since.get();
                progress.lock().unwrap_or_else(|e| e.into_inner()).call_from =
                    Some(self.time.now());
                mark("dwell", "", &format!("since={since} call_from={called}"));
                enter("dwell_call");
                let answer = self.lc_json(argv);
                progress.lock().unwrap_or_else(|e| e.into_inner()).call_to = Some(self.time.now());
                mark(
                    "dwell",
                    "",
                    &format!("since={since} call_from={called} call_to={}", wall_ms()),
                );
                answer
            },
            &ancestor,
            p.window_s,
            scheduler.as_deref(),
        );
        phase("blocked");
        if snap.readable {
            match self.listed_rows(&["list", "--state", "SUBMITTED,CERTIFIED"]) {
                // BDQ_READ_CONSIDERED="LcClient is the spira-lc door; no bdq"
                Ok(rows) => snap.blocked = crate::dependency::store_blocks(&rows),
                Err(why) => {
                    snap = wt::Snapshot {
                        activated_at: snap.activated_at,
                        activation: facts.current_activation(),
                        maintenance: facts.maintenance.clone(),
                        ..wt::blind(&format!("spira-lc list: {why}"))
                    }
                }
            }
        }
        phase("open_rounds");
        snap.open_rounds = self.open_rounds();
        snap.halt = facts.halt.clone();
        phase("mark_landed");
        wt::mark_landed(&mut snap, &|repo, tip| {
            let (named, root) = match wt::repo_root(&self.repo_map, repo) {
                Ok(root) => (repo, root),
                Err(_) => (
                    p.release_repo.as_str(),
                    wt::repo_root(&self.repo_map, &p.release_repo)?,
                ),
            };
            progress.lock().unwrap_or_else(|e| e.into_inner()).detail = named.to_string();
            mark("mark_landed", named, "");
            ancestor_in(
                &root,
                tip,
                &crate::watch_transitions::landing_ref(&root),
            )
        });
        phase("mark_gated");
        let pool = spira_config::admission::gate_occupancy(&self.run_dir, p.certify_par);
        wt::mark_gated(
            &mut snap,
            &wt::gates_of(
                &landing_pass::gateq::GateQueue::new(&self.run_dir).pending(),
                &pool.holders,
                self.host_slot_dir.as_deref().is_some_and(round_vm::host::HostSlot::is_held),
            ),
            &landing_pass::records::gate_backoffs(&self.run_dir),
        );
        snap.gate_slots_free = p.certify_par.saturating_sub(pool.used());
        if let Ok(map) = fs::read_to_string(&self.repo_map) {
            let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), self.home_repo.clone())]);
            let reg = spira_config::repos::Registry::new(Some(&map), &env, Path::new(""));
            wt::mark_prs(&mut snap, &|repo| reg.land(repo) == "pr");
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        snap.landing_quiet_s = wt::task_quiet_s(scheduler.as_deref(), "landing", now);
        progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enter("done");
        mark("done", "", "");
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }

    pub fn round_record_partition(&self) -> install::round_records::Partition {
        if !self.batches_on_store {
            return install::round_records::Partition {
                clear: vec![],
                held: vec![],
            };
        }
        let files = held_on(
            "throughput round files",
            &self.queue_dir,
            |i| i.tree(&self.queue_dir, 2),
            || Ok(install::round_records::round_files(&self.queue_dir)),
        )
        .unwrap_or_default();
        let (named, bare): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|f| !f.batch.is_empty() || !f.pr.is_empty());
        let mut parts = install::round_records::partition(&named, |batch| {
            match self.lc_json(&["show-batch", batch]) {
                Ok(v) => Ok(v["state"].as_str().map(str::to_string)),
                Err(e) if e.trim() == "{}" => Ok(None),
                Err(e) => Err(e),
            }
        });
        for f in &bare {
            if f.is_forge_state() {
                if let Some(why) = self.forge_state_refusal(&f.path) {
                    parts.held.push(why);
                }
            } else {
                parts.held.push(format!(
                    "{} names no round, so it cannot be told from a live record",
                    f.path.display()
                ));
            }
        }
        parts
    }

    /// Why a bare `forge-state` file is refused: `None` while the store holds an open batch for its repo, the file's live record.
    fn forge_state_refusal(&self, path: &Path) -> Option<String> {
        let repo = path
            .parent()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let lc = queue::real::RealLc {
            bin: None,
            client: Some(spira_store::lc_call::LcClient::socket(&self.lc_socket)),
        };
        match queue::batches::open_batches(&lc, &repo) {
            Ok(open) if !open.is_empty() => None,
            Ok(_) => Some(format!(
                "{} names no round and the store holds no open batch for {repo}",
                path.display()
            )),
            Err(e) => Some(format!(
                "{} names no round and the store cannot tell whether {repo} has an open batch: {e}",
                path.display()
            )),
        }
    }

    /// Removes the round record files in `input` (a JSON list of paths) that the store still says
    /// nothing live names, re-asked now: a file whose round opened since the observation stays.
    pub fn clear_round_records(&self, input: &str) -> Result<String, String> {
        let asked: Vec<PathBuf> = serde_json::from_str::<Vec<String>>(input)
            .map_err(|e| format!("round record paths unparsed: {e}"))?
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let parts = self.round_record_partition();
        let mut cleared = 0;
        for path in parts.clear.iter().filter(|p| asked.contains(p)) {
            fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
            cleared += 1;
        }
        Ok(format!(
            "cleared {cleared} of {}; {} refused",
            asked.len(),
            parts.held.len()
        ))
    }
}
