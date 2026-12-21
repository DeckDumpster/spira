//! What the alert watchers ask of the world: the throughput and transitions observes, the ship
//! head and the round records. [`Alerted`] is the configured [`World`] with the state only they keep.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use task_kernel::world::{map_rows, run_within_noting, ObserveTime, World};

use crate::gate_records::{self, GateRecords};
use crate::halt::read_halt;
use crate::landed_ancestry::{Ancestry, Answers, Question, Unread};
use deciders::watch_throughput as wtp;
use deciders::watch_throughput::{
    LastLanding, Records, RepoLanding, Snapshot as ThroughputSnapshot,
};

/// What the throughput observe's store calls share: the deadline less a margin for the rest of the observe.
const THROUGHPUT_STORE_BOUND: std::time::Duration =
    std::time::Duration::from_millis(wtp::DEADLINE_MS - 10_000);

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
    pub gate_records: GateRecords,
    pub ancestry: Ancestry,
}

impl Alerted {
    pub fn new(world: World) -> Alerted {
        Alerted {
            world,
            run_volume: RunVolume::default(),
            gate_records: GateRecords::default(),
            ancestry: Ancestry::default(),
        }
    }

    fn within(&self, observe_bound: (std::time::Instant, std::time::Duration)) -> Alerted {
        Alerted {
            world: World {
                observe_bound: Some(observe_bound),
                ..self.world.clone()
            },
            run_volume: self.run_volume.clone(),
            gate_records: self.gate_records.clone(),
            ancestry: self.ancestry.clone(),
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
    dyn Fn(&Path, &Path) -> crate::transitions::RunFacts + Send + Sync + std::panic::RefUnwindSafe,
>;

/// How long the observe waits for its run-volume reads before it goes on with what the last ones found.
const RUN_VOLUME_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Default)]
struct Last {
    facts: Option<crate::transitions::RunFacts>,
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
    fn facts(&self, run_dir: &Path, releases: &Path) -> crate::transitions::RunFacts {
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
                        None => crate::transitions::RunFacts::read(&run_dir, &releases),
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

    fn last(&self) -> Option<crate::transitions::RunFacts> {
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
    inputs.key().digest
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
    move |commit, release| {
        ancestor_in(
            &spira_config::repos::root_in_map(repo_map, repo)?,
            commit,
            release,
        )
    }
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

struct Landed {
    answers: Answers,
    /// A bead's repository to the one whose checkout answers for it.
    aliases: BTreeMap<String, String>,
    asked_landings: bool,
    /// How long the reads had been open when one was not read.
    open_s: Option<f64>,
}

impl Landed {
    fn asked_of<'a>(&'a self, repo: &'a str) -> &'a str {
        self.aliases.get(repo).map_or(repo, String::as_str)
    }
}

#[derive(serde::Deserialize)]
struct ThroughputParams {
    now: u64,
    /// The beads whose hold releases are read.
    #[serde(default)]
    history: Vec<String>,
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
    time: ObserveTime,
    /// The read of the current phase that is open, when the phase makes several.
    read: Option<(&'static str, std::time::Instant)>,
    unread: Vec<(&'static str, f64)>,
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
            time: time.clone(),
            read: None,
            unread: vec![],
        }
    }

    /// What is open: the read, else the phase.
    fn open(&self) -> &'static str {
        self.read.map_or(self.current, |(read, _)| read)
    }

    fn elapsed(&self) -> std::time::Duration {
        self.time.since(self.read.map_or(self.since, |(_, at)| at))
    }

    fn reading(&mut self, read: &'static str) {
        self.read = Some((read, self.time.now()));
    }

    fn enter(&mut self, next: &'static str) {
        let name = match self.current {
            "scheduler" => "spira_observe_phase_seconds_scheduler",
            "mark_landed" => "spira_observe_phase_seconds_mark_landed",
            "mark_gated" => "spira_observe_phase_seconds_mark_gated",
            _ => "",
        };
        if !name.is_empty() {
            self.done
                .push((name, self.time.since(self.since).as_secs_f64()));
        }
        self.read = None;
        self.current = next;
        self.since = self.time.now();
    }
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// How long before the engine's own deadline a still-running observe pushes what it has, so the reading is not later than the page.
const ENGINE_MARGIN_MS: u64 = 1_000;

/// What the wait for the gate records leaves of the observe's bound for the rest of the observe.
const AFTER_GATE_RECORDS: std::time::Duration = std::time::Duration::from_millis(500);

/// What the wait for the ancestry reads leaves of the observe's bound for the rest of the observe.
const AFTER_ANCESTRY: std::time::Duration = std::time::Duration::from_millis(1_000);

/// How long the observe's worker is awaited past the bound, so a store read that gives up on the bound names itself before the worker is abandoned.
const PHASE_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

fn to_json(s: &ThroughputSnapshot) -> Result<String, String> {
    serde_json::to_string(s).map_err(|e| e.to_string())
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

fn as_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

impl Alerted {
    /// What `watch.throughput` is given of what lies outside the control store: per repo, the beads
    /// landed on its landing ref by hour, the round record files, and the hold releases asked for.
    pub fn throughput_snapshot(&self, input: &str) -> Result<String, String> {
        let bounded = self.within((self.time.now(), THROUGHPUT_STORE_BOUND));
        bounded.throughput_observed(input)
    }

    fn throughput_observed(&self, input: &str) -> Result<String, String> {
        let p: ThroughputParams =
            serde_json::from_str(input).map_err(|e| format!("throughput params unparsed: {e}"))?;
        let halt = held_on(
            "throughput halt",
            &self.run_dir,
            |i| i.file(&self.run_dir.join("world.halted")),
            || Ok(read_halt(&self.run_dir)),
        )
        .unwrap_or_default();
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
            .and_then(task_kernel::activation::last_activation_in);
        let activation = releases
            .as_deref()
            .and_then(task_kernel::activation::current_activation_in);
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
        let landings = match self.landed_on_refs(p.now, &prefix) {
            Ok(l) => l,
            Err(e) => return to_json(&blind(format!("landings: {e}"))),
        };
        let released = match self.hold_releases(&p.history) {
            Ok(r) => r,
            Err(e) => return to_json(&store_down(format!("hold releases: {e}"))),
        };
        let parts = self.round_record_partition();
        let records = Records {
            clear: parts
                .clear
                .iter()
                .map(|f| f.display().to_string())
                .collect(),
            held: parts.held,
        };
        to_json(&ThroughputSnapshot {
            readable: true,
            landings,
            records,
            halt,
            activated_at,
            activation,
            maintenance,
            released,
            ..Default::default()
        })
    }

    /// When each of `beads` last had a hold lifted, which restamps nothing on its row.
    fn hold_releases(&self, beads: &[String]) -> Result<BTreeMap<String, Option<u64>>, String> {
        beads
            .iter()
            .map(|bead| {
                let history = self.lc_named(&["history", bead, "--machine", "bead"])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
                let released =
                    hold_released_at(&history).map_err(|e| format!("history {bead}: {e}"))?;
                Ok((bead.clone(), released))
            })
            .collect()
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

    /// What `watch.transitions` reads outside the store: the release machine records, the
    /// scheduler, and git on the tips and landings of the dwell it is handed. Anything
    /// unreadable, or no release ever recorded, answers BLIND rather than an empty table.
    pub fn transitions_snapshot(&self, input: &str) -> Result<String, String> {
        let bounded = self.within((self.time.now(), crate::transitions::STORE_BOUND));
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
                (asked_at_ms + crate::transitions::DEADLINE_MS)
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
                self.push_phase_durations(&seen, self.time.since(began));
                pushed_early.store(true, std::sync::atomic::Ordering::SeqCst);
            },
        );
        let phases = progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if answered.is_some() || !pushed_early.load(std::sync::atomic::Ordering::SeqCst) {
            self.push_phase_durations(&phases, self.time.since(began));
        }
        answered.unwrap_or_else(|| {
            use crate::transitions as wt;
            let (part, store) = wt::part_of(phases.open(), &phases.detail);
            let open = phases.elapsed().as_secs_f64();
            let seen = format!("open {open:.2} s");
            let waited = phases.before_start.map_or(String::new(), |b| format!(", the request waited {b:.2} s before the worker started"));
            let why = if store {
                format!("store unavailable: the {} phase of the observe ({part}) had not answered in its bound of {} s ({seen}{waited})", phases.open(), total.as_secs())
            } else {
                format!("{part} had not answered in its bound of {} s (the {} phase; {seen}{waited})", total.as_secs(), phases.open())
            };
            let seen = self.run_volume.last().unwrap_or_default();
            let blind = crate::transitions::Snapshot { not_store: !store, activated_at: seen.last_activation(), activation: seen.current_activation(), maintenance: seen.maintenance_seen(), halt: seen.halt.clone(), ..crate::transitions::blind(&why) };
            serde_json::to_string(&blind).map_err(|e| e.to_string())
        })
    }

    fn push_phase_durations(&self, phases: &Phases, bounded: std::time::Duration) {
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
        let sink = spira_otel::metrics::MetricsSink::for_component(
            self.metrics_endpoint.as_deref(),
            "spira-runtime",
        );
        let open = phases.open();
        let unread = phases.unread.clone();
        std::thread::spawn(move || {
            for (read, value) in unread {
                sink.push(
                    &[spira_otel::metrics::Point::Gauge {
                        name: "spira_observe_phase_seconds_open",
                        value,
                    }],
                    &[
                        ("component", "spira-runtime"),
                        ("operation", "watch.transitions"),
                        ("open_phase", read),
                    ],
                );
            }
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
        progress: &Arc<Mutex<Phases>>,
        enter: &dyn Fn(&str),
    ) -> Result<String, String> {
        use crate::transitions as wt;
        #[derive(serde::Deserialize)]
        struct P {
            window_s: u64,
            certify_par: u64,
            releases: PathBuf,
            release_repo: String,
            #[serde(default)]
            asked_at_ms: u64,
            #[serde(default)]
            dwell: Option<Value>,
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
        let phase = |name: &'static str| {
            progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .enter(name);
            mark(name, "", &format!("since={}", wall_ms()));
            enter(name);
        };
        let facts = self.run_volume.facts(&self.run_dir, &p.releases);
        phase("scheduler");
        let scheduler = spira_config::ticked::status_at(&self.control_socket).ok();
        phase("mark_landed");
        let ancestry = self.landed_ancestry(&facts, &p.release_repo, p.dwell.as_ref(), &|repo| {
            progress.lock().unwrap_or_else(|e| e.into_inner()).detail = repo.to_string();
            mark("mark_landed", repo, "");
        });
        let release_read = ancestry.answers.get(&p.release_repo).map(|c| &c.landings);
        let ancestor = |commit: &str, _: &str| match release_read {
            Some(Ok(found)) => Ok(found.contains(commit)),
            Some(Err(unread)) => Err(unread.why().to_string()),
            None => Err(format!("no checkout for repo {}", p.release_repo)),
        };
        let mut snap = wt::observe(
            &facts,
            &p.release_repo,
            &|_, _| Ok(p.dwell.clone()),
            &ancestor,
            p.window_s,
            scheduler.as_deref(),
        );
        if snap.readable {
            snap.activation = facts.current_activation();
            snap.maintenance = facts.maintenance_seen();
        }
        snap.halt = facts.halt.clone();
        let tips_of = |repo: &str| {
            let answer = ancestry.answers.get(ancestry.asked_of(repo));
            answer.map(|c| &c.tips)
        };
        wt::mark_landed(&mut snap, &|repo, tip| match tips_of(repo) {
            Some(Ok(found)) => Ok(found.contains(tip)),
            Some(Err(unread)) => Err(unread.why().to_string()),
            None => Err(format!("no checkout for repo {repo}")),
        });
        snap.landed_unread = snap
            .beads
            .iter()
            .filter(|b| matches!(b.state.as_str(), "SUBMITTED" | "CERTIFIED"))
            .filter_map(|b| {
                let unread = tips_of(&b.repo)?.as_ref().err()?;
                Some((b.repo.clone(), unread.why().to_string()))
            })
            .collect();
        // A landing not read is not a landing no release contains.
        if ancestry.asked_landings {
            if let Some(Err(unread)) = release_read {
                snap.landings_unread = Some(unread.why().to_string());
                snap.landed_after.remove(&p.release_repo);
            }
        }
        phase("mark_gated");
        let span = self
            .observe_bound
            .map_or(gate_records::WAIT, |(began, total)| {
                total
                    .saturating_sub(self.time.since(began))
                    .saturating_sub(AFTER_GATE_RECORDS)
                    .min(gate_records::WAIT)
            });
        let gates = self.gate_records.read(
            gate_records::Dirs {
                run: self.run_dir.clone(),
                host_slot: self.host_slot_dir.clone(),
                certify_par: p.certify_par,
            },
            span,
            &|read| {
                progress
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .reading(read.phase());
                mark(read.phase(), "", &format!("since={}", wall_ms()));
            },
        );
        {
            let mut seen = progress.lock().unwrap_or_else(|e| e.into_inner());
            seen.done
                .extend(gates.took.iter().map(|(read, s)| (read.gauge(), *s)));
            seen.unread = gates
                .open
                .iter()
                .map(|(read, s)| (read.phase(), *s))
                .chain(ancestry.open_s.map(|s| ("mark_landed", s)))
                .collect();
            seen.read = None;
        }
        let found = gates.found;
        if let Some(jobs) = &found.jobs {
            wt::mark_read(
                &mut snap,
                jobs,
                found.admission.as_ref().map(|pool| pool.holders.as_slice()),
                found.host_round.clone(),
                found.backoffs.as_deref().unwrap_or_default(),
            );
        }
        let unread: Vec<String> = gates
            .open
            .iter()
            .map(|(read, _)| wt::part_of(read.phase(), "").0)
            .collect();
        snap.gate_unread = (!unread.is_empty()).then(|| unread.join(", "));
        snap.gate_slots_free = found
            .admission
            .map_or(0, |pool| p.certify_par.saturating_sub(pool.used()));
        progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reading("mark_gated.repo_map");
        mark("mark_gated.repo_map", "", &format!("since={}", wall_ms()));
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

    /// Every git ancestry question the observe has, one read per checkout. A bead of a repository
    /// with no checkout is asked of the release repository's.
    fn landed_ancestry(
        &self,
        facts: &crate::transitions::RunFacts,
        release_repo: &str,
        dwell: Option<&Value>,
        waiting_on: &dyn Fn(&str),
    ) -> Landed {
        use crate::transitions as wt;
        let mut asked: BTreeMap<String, (String, Question)> = BTreeMap::new();
        let mut aliases = BTreeMap::new();
        let root = |repo: &str| spira_config::repos::root_in_map(&self.repo_map, repo).ok();
        let beads = dwell
            .and_then(|d| wt::snapshot_of(d, None, BTreeMap::new()).ok())
            .map(|s| s.beads)
            .unwrap_or_default();
        for b in beads
            .iter()
            .filter(|b| matches!(b.state.as_str(), "SUBMITTED" | "CERTIFIED"))
        {
            let Some(tip) = &b.tip else { continue };
            let Some((named, root)) = root(&b.repo)
                .map(|r| (b.repo.as_str(), r))
                .or_else(|| Some((release_repo, root(release_repo)?)))
            else {
                continue;
            };
            aliases.insert(b.repo.clone(), named.to_string());
            let entry = asked
                .entry(named.to_string())
                .or_insert((root, Question::default()));
            entry.1.tips.insert(tip.clone());
        }
        let releases = facts.releases.as_ref().and_then(|r| r.as_ref().ok());
        let in_effect = wt::releases_in_effect(
            releases.map_or(&[][..], Vec::as_slice),
            facts.current.as_ref(),
        );
        let landings: BTreeSet<String> = dwell
            .and_then(|d| d["landed_after"][release_repo].as_array())
            .into_iter()
            .flatten()
            .filter_map(|l| l["commit"].as_str())
            .filter(|c| !c.is_empty())
            .map(str::to_string)
            .collect();
        let mut asked_landings = false;
        if !landings.is_empty() && !in_effect.is_empty() {
            if let Some(root) = root(release_repo) {
                let entry = asked
                    .entry(release_repo.to_string())
                    .or_insert((root, Question::default()));
                asked_landings = true;
                entry.1.landings = landings;
                entry.1.releases = in_effect.into_iter().collect();
            }
        }
        let span = self
            .observe_bound
            .map_or(gate_records::WAIT, |(began, total)| {
                total
                    .saturating_sub(self.time.since(began))
                    .saturating_sub(AFTER_ANCESTRY)
                    .min(gate_records::WAIT)
            });
        let asked_at = self.time.now();
        let answers = self.ancestry.read(
            asked
                .into_iter()
                .map(|(repo, (root, q))| (repo, root, q))
                .collect(),
            &self.time,
            span,
            waiting_on,
        );
        let open_s = answers
            .values()
            .any(|c| matches!(c.tips, Err(Unread::Open(_))))
            .then(|| self.time.since(asked_at).as_secs_f64());
        Landed {
            answers,
            aliases,
            asked_landings,
            open_s,
        }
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
