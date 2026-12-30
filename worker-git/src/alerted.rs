//! What the alert watchers ask of the world: the throughput observe, the ship
//! head and the round records. [`Alerted`] is the configured [`World`] with the state only they keep.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use serde_json::Value;
use task_kernel::world::{map_rows, World};

use crate::halt::read_halt;
use deciders::watch_throughput as wtp;
use deciders::watch_throughput::{
    LastLanding, Records, RepoLanding, Snapshot as ThroughputSnapshot,
};
use spira_config::scoped_stop;

/// What the throughput observe's store calls share: the deadline less a margin for the rest of the observe.
const THROUGHPUT_STORE_BOUND: std::time::Duration =
    std::time::Duration::from_millis(wtp::DEADLINE_MS - 10_000);

/// The share of the observe's deadline the forge reads may take, all of them together.
const FORGE_BOUND: std::time::Duration = std::time::Duration::from_secs(20);

/// Each ask's batch mapped to what `read` makes of it, `None` for every one not read within `bound`.
fn read_within<D: Send + 'static, T: Send + 'static>(
    bound: std::time::Duration,
    asks: Vec<(wtp::RunAsk, D)>,
    read: impl Fn(&(wtp::RunAsk, D)) -> Option<T> + Send + 'static,
) -> BTreeMap<String, Option<T>> {
    let mut out: BTreeMap<String, Option<T>> =
        asks.iter().map(|(a, _)| (a.batch.clone(), None)).collect();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for ask in &asks {
            if tx.send((ask.0.batch.clone(), read(ask))).is_err() {
                break;
            }
        }
    });
    let until = std::time::Instant::now() + bound;
    while let Ok((batch, got)) =
        rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
    {
        out.insert(batch, got);
    }
    out
}

/// A run as its `run-metadata` reports it. Its time limit is the one its workflow declares, else
/// `repo`'s `SPIRA_QUEUE_CI_MAXSEC` as `setting` reads it. A run whose state or start cannot be
/// read is not taken as running.
fn ci_run(meta: &str, repo: &str, setting: impl Fn(&str) -> Option<String>) -> wtp::CiRun {
    let (started, last_activity) = queue::ops::verdict::parse_run_metadata(meta);
    let unfinished = meta
        .lines()
        .filter_map(|l| l.strip_prefix("run-status: "))
        .any(|s| s.trim() != "completed");
    let limit = || {
        queue::ops::verdict::parse_declared_timeout(meta).or_else(|| {
            let key = "SPIRA_QUEUE_CI_MAXSEC";
            queue::real::repo_override(key, repo, &setting)
                .or_else(|| setting(key))?
                .trim()
                .parse()
                .ok()
        })
    };
    wtp::CiRun {
        last_activity,
        due: started
            .filter(|_| unfinished)
            .and_then(|at| Some(at.saturating_add(limit()?))),
    }
}

/// The batches whose pass waits for the host round slot: its results say so, and the process
/// that wrote it lives.
fn slot_waiting(run: &Path) -> BTreeSet<String> {
    fs::read_dir(run.join("rounds"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let batch = name.strip_suffix(".results")?;
            let pid = fs::read_to_string(e.path().join(round_vm::host::SLOT_WAIT_FILE)).ok()?;
            spira_config::proc_table::exists_named(pid.trim()).then(|| batch.to_string())
        })
        .collect()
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

/// The world as the alert observes read it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Alerted {
    pub world: World,
}

impl Alerted {
    pub fn new(world: World) -> Alerted {
        Alerted { world }
    }

    fn within(&self, observe_bound: (std::time::Instant, std::time::Duration)) -> Alerted {
        Alerted {
            world: World {
                observe_bound: Some(observe_bound),
                ..self.world.clone()
            },
        }
    }
}

impl Deref for Alerted {
    type Target = World;

    fn deref(&self) -> &World {
        &self.world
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

#[derive(serde::Deserialize)]
struct ThroughputParams {
    now: u64,
    /// The beads whose hold releases are read.
    #[serde(default)]
    history: Vec<String>,
    /// The forge batches whose CI runs are read.
    #[serde(default)]
    runs: Vec<wtp::RunAsk>,
}

/// The repos a recorded stop keeps from landing a submitted item.
fn landing_stopped(run: &Path) -> BTreeSet<String> {
    scoped_stop::repo_stops(run)
        .into_iter()
        .filter(|s| s.lanes.iter().any(|l| l == "rounds" || l == "land"))
        .map(|s| s.repo)
        .collect()
}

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
        bounded.throughput_observed(
            input,
            || spira_config::process::cfg("SPIRA_ID_PREFIX"),
            || bounded.lc_named(&["mending", "list", "--live"]),
        )
    }

    fn throughput_observed(
        &self,
        input: &str,
        id_prefix: impl FnOnce() -> Result<String, String>,
        live_mendings: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String> {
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
            id_prefix,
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
        let mendings = match live_mendings()
            .and_then(|printed| serde_json::from_str(&printed).map_err(|e| e.to_string()))
        {
            Ok(m) => m,
            Err(e) => return to_json(&store_down(format!("mending rows: {e}"))),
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
            reserved: scoped_stop::reserved_ids(&self.run_dir),
            stopped: landing_stopped(&self.run_dir),
            runs: self.forge_runs(&p.runs),
            slot_waiting: slot_waiting(&self.run_dir),
            mendings,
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

    /// The CI run on each batch's branch; one that cannot be read in time says nothing.
    fn forge_runs(&self, asks: &[wtp::RunAsk]) -> BTreeMap<String, Option<wtp::CiRun>> {
        let registry = crate::queue_step::registry().ok();
        let dirs: Vec<(wtp::RunAsk, Option<PathBuf>)> = asks
            .iter()
            .map(|a| {
                let dir = registry
                    .as_ref()
                    .and_then(|r| crate::queue_step::root(r, &a.repo).ok());
                (a.clone(), dir)
            })
            .collect();
        read_within(FORGE_BOUND, dirs, |(a, dir)| {
            let dir = dir.as_ref()?;
            let forge = |verb: &str, args: &[&str]| {
                let r = crate::queue_step::forge_call(dir, verb, args, None)?;
                if r.ok() {
                    Ok(r.out)
                } else {
                    Err(r.err)
                }
            };
            let (_, meta) = crate::queue_step::listed_run(&forge, &a.branch)?;
            Some(ci_run(&meta, &a.repo, |key| {
                spira_config::process::cfg(key).ok()
            }))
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

#[cfg(test)]
mod tests {
    use spira_test_id::test_id;

    use super::*;

    #[test_id(twq4n7d)]
    #[test]
    fn only_a_stop_of_the_rounds_or_land_lane_keeps_a_repo_from_landing() {
        let d = testkit::TempDir::new("throughput-stops");
        for (repo, lane) in [
            ("a", "rounds"),
            ("b", "land"),
            ("c", "claims"),
            ("d", "publish"),
        ] {
            scoped_stop::pause_repo(d.path(), repo, &[lane.into()], "o", "r", "u", 1).unwrap();
        }
        let stopped: Vec<String> = landing_stopped(d.path()).into_iter().collect();
        assert_eq!(stopped, ["a", "b"]);
    }

    #[test_id(tn5w8ke)]
    #[test]
    fn a_forge_read_that_never_answers_dates_nothing_and_keeps_what_was_read() {
        let asks = ["quick", "hung"].map(|batch| {
            let ask = wtp::RunAsk {
                batch: batch.into(),
                ..Default::default()
            };
            (ask, ())
        });
        let (_hold, never) = std::sync::mpsc::channel::<()>();
        let never = std::sync::Mutex::new(never);
        let bound = std::time::Duration::from_millis(200);
        let read = read_within(bound, asks.into(), move |(a, ())| {
            if a.batch == "hung" {
                let _ = never.lock().map(|r| r.recv());
            }
            Some(7)
        });
        assert_eq!(read["quick"], Some(7));
        assert_eq!(read["hung"], None);
    }

    #[test_id(t1kvk6d)]
    #[test]
    fn a_run_is_waited_on_while_unfinished_until_its_declared_or_configured_limit() {
        let settings = |key: &str| match key {
            "SPIRA_QUEUE_CI_MAXSEC" => Some("5000".to_string()),
            "SPIRA_QUEUE_CI_MAXSEC_MY_REPO" => Some("7000".to_string()),
            _ => None,
        };
        let due = |meta: &str, repo: &str| ci_run(meta, repo, settings).due;
        let running = "run-status: in_progress\nstarted-at: 1000\n";
        let declared = format!("{running}timeout-sec: 2400\n");
        assert_eq!(due(&declared, "my-repo"), Some(3400));
        assert_eq!(due(running, "other"), Some(6000));
        assert_eq!(due(running, "my-repo"), Some(8000));
        let queued = "run-status: queued\nstarted-at: 1000\n";
        assert_eq!(due(queued, "other"), Some(6000));
        let ended = "run-status: completed\nstarted-at: 1000\nlast-activity: 1500\n";
        assert_eq!(
            ci_run(ended, "other", settings),
            wtp::CiRun {
                last_activity: Some(1500),
                due: None
            }
        );
        assert_eq!(due("started-at: 1000\n", "other"), None, "no state read");
        assert_eq!(due("", "other"), None, "a failed read");
    }

    #[test_id(tj3r9xa)]
    #[test]
    fn the_observe_hands_on_the_reservations_the_stops_and_each_run_asked_for() {
        let d = testkit::TempDir::new("throughput-observe");
        let map = d.path().join("map");
        fs::write(&map, "").unwrap();
        scoped_stop::reserve(d.path(), "sp-held", "o", "r", "", 1).unwrap();
        scoped_stop::pause_repo(d.path(), "a", &["land".into()], "o", "r", "u", 1).unwrap();
        let world = World {
            run_dir: d.path().to_path_buf(),
            queue_dir: d.path().join("queue"),
            repo_map: map,
            ..Default::default()
        };
        let asked = r#"{"now":100,"runs":[{"batch":"bt","repo":"nowhere","branch":"queue/b"}]}"#;
        let row = r#"[{"batch_id":"bt","pass":1,"suite":"unit-tests","state":"WAITING","picked_at":null,"deadline":null,"triage_ended_at":null,"diagnosis":null,"returned":[],"probes":[],"expired":false,"version":1,"failed_at":90,"mender":null}]"#;
        let said = Alerted::new(world)
            .throughput_observed(asked, || Ok("sp".into()), || Ok(row.into()))
            .unwrap();
        let snap: ThroughputSnapshot = serde_json::from_str(&said).unwrap();
        assert!(snap.readable, "{}", snap.why);
        assert!(snap.reserved.contains("sp-held"));
        assert!(snap.stopped.contains("a"));
        assert_eq!(snap.runs, BTreeMap::from([("bt".to_string(), None)]));
        assert_eq!(snap.mendings[0].suite, "unit-tests");
    }
}
