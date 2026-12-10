//! `watch.transitions`' row: its decision is the `watch-transitions` decider's, called on the
//! decider contract; here are the observe it asks (the dwell, which stays a store read chained on
//! the release records' answer, and every read outside the store), the read of what stood when
//! the observe answered nothing, and the log the decider's lines are appended to.

use std::collections::BTreeMap;
use std::path::Path;

use runtime::event::*;
use spira_config::process::cfg;
use task_kernel::decide::Wiring;

pub use deciders::watch_transitions::*;

/// What an observe's store calls share: the deadline less a margin for the rest of the observe.
pub const STORE_BOUND: std::time::Duration = std::time::Duration::from_millis(DEADLINE_MS - 5_000);

/// The config the process's own keys make.
pub fn pinned() -> Result<Config, String> {
    Config::read(&|key| cfg(key))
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
    pinned().map_or(DEFAULT_PERIOD_MS, |c| c.period_ms())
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
    out.extend(pinned().map(|c| c.releases));
    out.extend(task_kernel::dirs::repo_map_files(s));
    out.sort();
    out.dedup();
    out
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

    /// The maintenance, with whether the process that owns it lives.
    pub fn maintenance_seen(&self) -> Option<Maintenance> {
        self.maintenance
            .as_ref()
            .map(|m| crate::world::maintenance_of(m, spira_world::freeze::owner_alive(m)))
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
        maintenance: facts.maintenance_seen(),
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

/// What stood when the observe answered nothing, read for `ask`: the activation whose window
/// held at the ask or at the answer, the maintenance and whether its owner lives, and after a
/// timeout the observe's phase marker.
pub fn unanswered_at(cfg: &Config, ask: &Unasked) -> Unanswered {
    let window = |at_ms: u64| {
        crate::activation::activation_window(&cfg.run, at_ms / 1000, cfg.activation_bound_s)
    };
    Unanswered {
        activation: window(ask.asked_at_ms).or_else(|| window(ask.at_ms)),
        maintenance: spira_world::freeze::read_maintenance(&cfg.run)
            .map(|m| crate::world::maintenance_of(&m, spira_world::freeze::owner_alive(&m))),
        open: ask
            .timed_out
            .then(|| open_at_timeout(&cfg.run, ask.asked_at_ms, ask.at_ms)),
    }
}

fn unanswered_run(input: &str) -> Result<String, String> {
    let ask: Unasked = serde_json::from_str(input).map_err(|e| format!("{UNANSWERED}: {e}"))?;
    serde_json::to_string(&unanswered_at(&pinned()?, &ask)).map_err(|e| e.to_string())
}

/// The decider on its own stream, with the batchers' and the landing task's carries and the
/// waiting rows and rounds handed to it; a config value it refuses stops this row alone.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "watch.transitions.heard",
        source: None,
    };
    crate::decided::registration::<Decide>(NAME, wiring, pinned)
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("watch.transitions/boot", STREAM, EventKind::new(TICK, ""))
}

// ---- the task's row ----

/// The store prefixes whose change wakes the row, and the readiness its declared row read joins.
pub const READS: task_kernel::Reads = task_kernel::Reads::Looks {
    wakes: &["lifecycle/", "batches/", "deliveries/", "planning/"],
    looks: &["readiness/"],
};

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: READS,
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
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
            (LOG_APPEND, |_, _, s| log_append(&pinned()?, &s.input)),
            (UNANSWERED, |_, _, s| unanswered_run(&s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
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
    (
        "watch.transitions.unanswered",
        runtime::pools::EffectClass::Host,
    ),
];

/// The decision on a snapshot as effect specs, as the scheduler runs them: the pure tests'
/// view of [`deciders::watch_transitions::decide`].
#[cfg(test)]
#[allow(hidden_glob_reexports)] // the pure tests call the decision by its old name and shape
fn decide(carry: &Carry, snap: &Snapshot, now_ms: u64, cfg: &Config) -> (Carry, Vec<EffectSpec>) {
    let (next, acts) = deciders::watch_transitions::decide(carry, snap, now_ms, cfg);
    let specs = acts
        .into_iter()
        .filter_map(|a| match a {
            decider::Effect::Publish(change) => {
                Some(task_kernel::watch_topics::effect(&change, now_ms))
            }
            decider::Effect::Request(r) => {
                Some(EffectSpec::keyed(&r.name, &r.key, &r.input, r.deadline_ms))
            }
            _ => None,
        })
        .collect();
    (next, specs)
}

#[cfg(test)]
use std::collections::BTreeSet;
#[cfg(test)]
use task_kernel::answers::WATCH_PUBLISH;
#[cfg(test)]
use task_kernel::watch_topics::Standing;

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
}

#[cfg(test)]
mod unanswered {
    use super::*;
    use release::machine::{Release, ReleaseEvent, ReleaseState};

    const ACTIVATED_AT: u64 = 1_700_000_000;
    const BOUND_S: u64 = 90;

    fn cfg(run: &Path) -> Config {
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
            releases: run.join("releases"),
            repo_map: run.join("map"),
            activation_bound_s: BOUND_S,
            run: run.into(),
        }
    }

    fn activated(run: &Path) {
        let event = ReleaseEvent {
            to: ReleaseState::Activated,
            reason: String::new(),
            at: ACTIVATED_AT,
            restarted: vec![],
        };
        let r = Release {
            sha: "a".repeat(40),
            events: vec![event],
        };
        release::machine::save(&run.join("release"), &r).unwrap();
    }

    fn maintained_by(run: &Path, pid: u32) {
        let m = spira_world::freeze::Maintenance {
            owner: "restore".into(),
            why: "restore".into(),
            since: ACTIVATED_AT,
            pid,
        };
        std::fs::write(
            spira_world::freeze::maintenance_path(run),
            serde_json::to_vec(&m).unwrap(),
        )
        .unwrap();
    }

    /// Asked inside the activation window, answered after it closed.
    fn ask() -> Unasked {
        Unasked {
            asked_at_ms: (ACTIVATED_AT + 10) * 1000,
            at_ms: (ACTIVATED_AT + BOUND_S + 100) * 1000,
            why: "timed out".into(),
            timed_out: false,
        }
    }

    #[test_id(tweikz0)]
    #[test]
    fn what_stood_is_the_activation_open_at_the_ask_and_a_maintenance_whose_owner_is_gone() {
        let dir = testkit::TempDir::new("unanswered");
        let none = unanswered_at(&cfg(dir.path()), &ask());
        assert_eq!(none.activation, None);
        assert_eq!(none.maintenance, None);

        activated(dir.path());
        maintained_by(dir.path(), u32::MAX);
        let found = unanswered_at(&cfg(dir.path()), &ask());
        assert_eq!(found.activation.map(|a| a.since), Some(ACTIVATED_AT));
        let m = found.maintenance.expect("the planted maintenance");
        assert_eq!(m.owner, "restore");
        assert!(!m.owner_alive);

        maintained_by(dir.path(), std::process::id());
        let alive = unanswered_at(&cfg(dir.path()), &ask());
        assert!(alive.maintenance.is_some_and(|m| m.owner_alive));
    }
}
