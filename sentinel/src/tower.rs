//! CHECK 6's twelve watchtower detectors: each one's `watchtower` library entry, its
//! configuration read through the one config door. A key that does not resolve refuses that
//! one check naming the key, never the process. A halted world skips every check.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use watchtower::process::{getenv, getenv_i64};
use watchtower::{
    conditions, czar_outcome, deploy_fault, dolt_drop, drift, git, lock_holders, pr_stall, probes,
    release_skew, sccache_wedge, session_leftover, slow_query, throttle,
};

/// The checks, in the order CHECK 6 ran them (`dispatch.rs`).
pub const CHECKS: [&str; 12] = [
    "throttle-check",
    "czar-outcome-check",
    "pr-stall-check",
    "lock-holders-check",
    "release-skew-check",
    "deploy-fault-check",
    "sccache-wedge-check",
    "conditions-check",
    "slow-query-check",
    "dolt-drop-check",
    "drift-check",
    "session-leftover-check",
];

fn reg(k: &str) -> Result<String, String> {
    spira_config::process::cfg(k)
}

fn reg_i64(k: &str) -> Result<i64, String> {
    spira_config::process::cfg_parse::<i64>(k)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn client() -> Result<spira_store::lc_call::LcClient, String> {
    spira_store::lc_call::LcClient::configured()
}

/// What the checks keep from pass to pass, held by the process that runs them: the probes' own memory and each
/// check's last answer with what it was decided from.
#[derive(Default)]
pub struct Carry {
    probes: std::sync::Mutex<probes::Carry>,
    held: std::sync::Mutex<std::collections::HashMap<String, Held>>,
}

struct Held {
    key: u64,
    until: i64,
    said: String,
}

static DETECTOR_RUNS: AtomicU64 = AtomicU64::new(0);

/// The detector runs this process has made, by `run` and so by `observe` when its answer was not held.
pub fn detector_runs() -> u64 {
    DETECTOR_RUNS.load(Ordering::SeqCst)
}

/// The longest a detector's answer stands over inputs that do not move.
pub const HOLD_SECS: i64 = 600;

/// What moved in the world that no file shows: the store's lifecycle, readiness and planning rows
/// (never the conditions, incidents or `runtime/` keys the scheduler and the detectors write), and the units.
/// With no `rows` nothing says the store is unmoved, so nothing is held.
#[derive(Clone, Copy, Default)]
pub struct Moves {
    pub rows: Option<u64>,
    /// A digest of the unit moves and of the settle window after a dwarf starts.
    pub units: u64,
}

/// What one detector decides from, and the latest it is read again.
#[derive(Default)]
struct Watch {
    rows: bool,
    units: bool,
    files: Vec<PathBuf>,
    refs: Vec<PathBuf>,
    values: Vec<String>,
    due_secs: i64,
}

impl Watch {
    fn due(mut self, secs: i64) -> Self {
        self.due_secs = secs.clamp(1, HOLD_SECS);
        self
    }

    fn value(mut self, v: impl ToString) -> Self {
        self.values.push(v.to_string());
        self
    }

    fn files(mut self, f: impl IntoIterator<Item = PathBuf>) -> Self {
        self.files.extend(f);
        self
    }

    fn moves_key(&self, moves: Moves) -> u64 {
        let mut h = DefaultHasher::new();
        self.rows.then_some(moves.rows).hash(&mut h);
        self.units.then_some(moves.units).hash(&mut h);
        self.values.hash(&mut h);
        h.finish()
    }

    fn files_key(&self) -> u64 {
        let mut h = DefaultHasher::new();
        for f in &self.files {
            f.hash(&mut h);
            std::fs::metadata(f)
                .ok()
                .map(|m| (m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
                .hash(&mut h);
        }
        for r in &self.refs {
            spira_config::git_refs::refs_digest(r).hash(&mut h);
        }
        h.finish()
    }
}

fn dir_entries(dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    all.push(dir.to_path_buf());
    all.sort();
    all
}

/// The checkout the queue checks read refs in: the home repository's.
fn queue_checkout() -> Result<String, String> {
    watchtower::seams::mapped_checkout(&watchtower::seams::registry()?, &reg("SPIRA_HOME_REPO")?)
}

fn registered_roots() -> Vec<PathBuf> {
    let Ok(reg) = watchtower::seams::registry() else {
        return vec![];
    };
    reg.all()
        .into_iter()
        .filter_map(|n| reg.root(&n))
        .map(PathBuf::from)
        .collect()
}

/// The inputs `check` decides from. An `Err` is a key that does not resolve: that check is run, and says so.
fn watch(check: &str, run: &Path) -> Result<Watch, String> {
    let stall_mins = || reg_i64("SPIRA_QUEUE_THROTTLE_STALL_MINS");
    let w = Watch {
        rows: true,
        ..Watch::default()
    };
    Ok(match check {
        "throttle-check" => {
            let stamp = getenv("SPIRA_THROTTLE_STAMP")
                .map(PathBuf::from)
                .unwrap_or_else(|| run.join("queue-throttled"));
            let w = Watch {
                refs: vec![PathBuf::from(queue_checkout()?)],
                ..w
            };
            w.files([stamp])
                .value(reg_i64("SPIRA_QUEUE_THROTTLE_DEPTH_AT")?)
                .value(reg_i64("SPIRA_QUEUE_THROTTLE_RELEASE_AT")?)
                .value(stall_mins()?)
                .value(reg("SPIRA_QUEUE_THROTTLE_OVERRIDE")?)
                .value(getenv("SPIRA_TC_LAND_REF").unwrap_or_default())
                .due(stall_mins()? * 60)
        }
        "czar-outcome-check" => {
            let (outcome, unclaimed) = (
                reg_i64("SPIRA_CZAR_OUTCOME_MINS")?,
                reg_i64("SPIRA_CZAR_UNCLAIMED_MINS")?,
            );
            w.value(outcome)
                .value(unclaimed)
                .value(reg("SPIRA_CZAR_LABEL")?)
                .value(reg_i64("SPIRA_CZAR_OUTCOME_LOOKBACK_HOURS")?)
                .due(outcome.min(unclaimed) * 60)
        }
        "pr-stall-check" => {
            let mins = reg_i64("SPIRA_PR_STALL_MINS")?;
            let w = Watch {
                refs: registered_roots(),
                ..w
            };
            w.files([PathBuf::from(reg("SPIRA_REPO_MAP")?)])
                .value(mins)
                .due(mins.min(30) * 60)
        }
        "lock-holders-check" => {
            let queue = PathBuf::from(reg("SPIRA_QUEUE_DIR")?);
            let locks = watchtower::lock_holders::lock_files(run, &queue);
            let w = Watch {
                refs: vec![PathBuf::from(queue_checkout()?)],
                ..w
            };
            w.files(locks)
                .files(dir_entries(&queue))
                .value(stall_mins()?)
                .due(stall_mins()? * 60)
        }
        "release-skew-check" => {
            let max = getenv_i64("SPIRA_RELEASE_SKEW_MAX_SECS", 3600);
            Watch {
                units: true,
                ..Watch::default()
            }
            .files([run.join("release-skew.since")])
            .value(max)
            .value(getenv_i64("SPIRA_RELEASE_SKEW_DWARF_MAX_SECS", 14400))
            .value(getenv("SPIRA_SYSTEMCTL").unwrap_or_default())
            .due(max)
        }
        "deploy-fault-check" => {
            let queue = PathBuf::from(reg("SPIRA_QUEUE_DIR")?);
            let mut files = dir_entries(&queue);
            files.extend(
                std::fs::read_dir(&queue)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path().join("deploy-fault")),
            );
            files.extend(
                reg("SPIRA_RELEASES")
                    .ok()
                    .filter(|r| !r.is_empty())
                    .map(PathBuf::from)
                    .into_iter()
                    .flat_map(|r| dir_entries(&r)),
            );
            files.push(PathBuf::from(reg("SPIRA_REPO_MAP")?));
            let retry = getenv_i64("SPIRA_DEPLOY_FAULT_RETRY_SECS", 1800);
            Watch::default()
                .files(files)
                .value(retry)
                .value(getenv("SPIRA_RELEASE_BIN").unwrap_or_default())
                .due(retry)
        }
        "sccache-wedge-check" => {
            let stale = getenv_i64("SPIRA_SCCACHE_WEDGE_MINS", 10) * 60;
            Watch {
                units: true,
                ..Watch::default()
            }
            .value(stale)
            .value(getenv("SPIRA_CGROUP_ROOT").unwrap_or_default())
            .value(getenv("SPIRA_SCCACHE_BIN").unwrap_or_default())
            .due(stale)
        }
        "conditions-check" => {
            let releases = reg("SPIRA_RELEASES")?;
            let w = Watch { units: true, ..w };
            w.files(dir_entries(Path::new(&releases)))
                .value(&releases)
                .value(reg_i64("SPIRA_RELEASES_KEEP")?)
                .value(reg_i64("SPIRA_RELEASE_STALE_SECS")?)
                .value(reg_i64("SPIRA_DISK_FLOOR_PCT")?)
                .due(reg_i64("SPIRA_PSI_SUSTAIN_SECS")?.max(60))
        }
        "slow-query-check" => {
            let log = getenv("SPIRA_SLOW_QUERY_LOG")
                .map(PathBuf::from)
                .unwrap_or_else(|| run.join("slow-queries.log"));
            Watch::default()
                .files([
                    log,
                    run.join("slow-queries.offset"),
                    run.join("slow-queries.quiet-since"),
                ])
                .value(reg("SPIRA_SLOW_QUERY_MS")?)
                .value(reg("SPIRA_METRICS_ENDPOINT")?)
                // A spent retry budget arrives in the metrics store, which no file shows.
                .due(60)
        }
        "dolt-drop-check" => {
            let log = getenv("SPIRA_DOLT_LOG")
                .map(PathBuf::from)
                .unwrap_or_else(|| run.join("dolt-beads.log"));
            Watch::default()
                .files([log])
                .value(getenv_i64("SPIRA_DOLT_DROP_WINDOW_MINS", 5))
                .value(getenv_i64("SPIRA_DOLT_DROP_PER_MIN", 30))
                .due(HOLD_SECS)
        }
        "drift-check" => {
            let target =
                watchtower::drift::checkout_target(getenv("SPIRA_REPO"), getenv("SPIRA_RELEASE"))
                    .unwrap_or_default();
            let units = PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".config/systemd/user");
            let git = Path::new(&target).join(".git");
            Watch::default()
                .files(dir_entries(&units))
                .files([git.join("index"), git.join("HEAD")])
                .value(&target)
                .due(HOLD_SECS)
        }
        "session-leftover-check" => {
            let units = PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".config/systemd/user");
            Watch { units: true, ..w }
                .files(dir_entries(&units))
                .due(HOLD_SECS)
        }
        other => return Err(format!("{other} is not one of CHECK 6's watchtower checks")),
    })
}

fn session_leftover(n: i64, run: &Path) -> Result<String, String> {
    let host = session_leftover::RealHost {
        podman: "podman".into(),
        systemctl: "systemctl".into(),
        unit_dir: PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
            .join(".config/systemd/user"),
    };
    let beads = session_leftover::RealBeads {
        lc: client()?,
        run: run.to_path_buf(),
    };
    Ok(session_leftover::check(
        n,
        run,
        &reg("SPIRA_DB")?,
        &reg("SPIRA_HOME_REPO")?,
        &session_leftover::Cfg {
            cap: session_leftover::CAP,
        },
        &host,
        &beads,
    ))
}

/// One check as `run` does, unless its answer is held: what it last said stands while nothing it decides from has
/// moved and the time it is due at has not come, and then it runs nothing and files nothing.
pub fn observe(check: &str, carry: &Carry, moves: Moves) -> Result<String, String> {
    let run_dir = PathBuf::from(reg("SPIRA_RUN")?);
    if run_dir.join("world.halted").is_file() || moves.rows.is_none() {
        return run(check, carry);
    }
    let Ok(w) = watch(check, &run_dir) else {
        return run(check, carry);
    };
    let (key, n) = (w.moves_key(moves), now());
    let before = w.files_key();
    let held = carry
        .held
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(check)
        .filter(|h| h.key == hash2(key, before) && n < h.until)
        .map(|h| h.said.clone());
    if let Some(said) = held {
        return Ok(said);
    }
    let said = run(check, carry)?;
    if !said.contains(" skipped") {
        // Files are keyed after the run: the detector's own stamps are not a move.
        let held = Held {
            key: hash2(key, w.files_key()),
            until: n + w.due_secs,
            said: said.clone(),
        };
        carry
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(check.to_string(), held);
    }
    Ok(said)
}

fn hash2(a: u64, b: u64) -> u64 {
    let mut h = DefaultHasher::new();
    (a, b).hash(&mut h);
    h.finish()
}

/// One check, by its CHECKS name; `Ok` names what ran.
pub fn run(check: &str, carry: &Carry) -> Result<String, String> {
    let run = PathBuf::from(reg("SPIRA_RUN")?);
    if run.join("world.halted").is_file() {
        return Ok(format!("watchtower: {check} skipped — world is halted"));
    }
    DETECTOR_RUNS.fetch_add(1, Ordering::SeqCst);
    let n = now();
    match check {
        "throttle-check" => throttle_check(n, &run)?,
        "czar-outcome-check" => {
            let cfg = czar_outcome::Cfg {
                outcome_mins: reg_i64("SPIRA_CZAR_OUTCOME_MINS")?,
                unclaimed_mins: reg_i64("SPIRA_CZAR_UNCLAIMED_MINS")?,
                label: reg("SPIRA_CZAR_LABEL")?,
                lookback_hours: reg_i64("SPIRA_CZAR_OUTCOME_LOOKBACK_HOURS")?,
            };
            czar_outcome::run(
                n,
                &client()?,
                &run,
                &reg("SPIRA_DB")?,
                &reg("SPIRA_HOME_REPO")?,
                &cfg,
            );
        }
        "pr-stall-check" => {
            let cfg = pr_stall::Cfg::from_mins(reg_i64("SPIRA_PR_STALL_MINS")?);
            pr_stall::run(n, &run, &reg("SPIRA_DB")?, &reg("SPIRA_HOME_REPO")?, &cfg);
        }
        "lock-holders-check" => return lock_holders_check(n, &run),
        "release-skew-check" => {
            let cfg = release_skew::Cfg {
                systemctl: getenv("SPIRA_SYSTEMCTL"),
                max_secs: getenv_i64("SPIRA_RELEASE_SKEW_MAX_SECS", 3600),
                dwarf_max_secs: getenv_i64("SPIRA_RELEASE_SKEW_DWARF_MAX_SECS", 14400),
            };
            release_skew::run(n, &run, &reg("SPIRA_DB")?, &reg("SPIRA_HOME_REPO")?, &cfg);
        }
        "deploy-fault-check" => {
            let release_bin = match getenv("SPIRA_RELEASE_BIN") {
                Some(b) => b,
                None => spira_config::release_env::tool("release")?,
            };
            let cfg = deploy_fault::Cfg::resolve(
                release_bin,
                getenv_i64("SPIRA_DEPLOY_FAULT_RETRY_SECS", 1800),
                getenv_i64("SPIRA_DEPLOY_FAULT_BUILD_TIMEOUT", 1800).max(1) as u64,
                reg("SPIRA_RELEASES")
                    .ok()
                    .filter(|r| !r.is_empty())
                    .map(PathBuf::from),
                runtime::units::host(getenv("SPIRA_SYSTEMCTL").as_deref()),
            )?;
            deploy_fault::run(
                n,
                &PathBuf::from(reg("SPIRA_QUEUE_DIR")?),
                &run,
                &reg("SPIRA_DB")?,
                &reg("SPIRA_HOME_REPO")?,
                &cfg,
            );
        }
        "sccache-wedge-check" => {
            let cfg = sccache_wedge::Cfg {
                stale_secs: getenv_i64("SPIRA_SCCACHE_WEDGE_MINS", 10) * 60,
                units: runtime::units::host(getenv("SPIRA_SYSTEMCTL").as_deref()),
                cgroup_root: getenv("SPIRA_CGROUP_ROOT")
                    .unwrap_or_else(|| system_paths::SYS_FS_CGROUP.to_string()),
            };
            sccache_wedge::run(
                n,
                &run,
                &reg("SPIRA_DB")?,
                &reg("SPIRA_HOME_REPO")?,
                &cfg,
                &mut carry
                    .probes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .sccache,
            );
        }
        "conditions-check" => {
            return Ok(format!(
                "watchtower: conditions-check ran; {}",
                conditions_check(
                    n,
                    &run,
                    &mut carry.probes.lock().unwrap_or_else(|e| e.into_inner())
                )?
            ))
        }
        "slow-query-check" => {
            let log = getenv("SPIRA_SLOW_QUERY_LOG")
                .map(PathBuf::from)
                .unwrap_or_else(|| run.join("slow-queries.log"));
            let threshold_ms = reg("SPIRA_SLOW_QUERY_MS")?
                .trim()
                .parse::<u64>()
                .map_err(|e| format!("SPIRA_SLOW_QUERY_MS: {e}"))?;
            slow_query::run(
                n,
                &run,
                &log,
                &reg("SPIRA_DB")?,
                &reg("SPIRA_HOME_REPO")?,
                threshold_ms,
                &reg("SPIRA_METRICS_ENDPOINT")?,
            );
        }
        "dolt-drop-check" => {
            let log = getenv("SPIRA_DOLT_LOG")
                .map(PathBuf::from)
                .unwrap_or_else(|| run.join("dolt-beads.log"));
            dolt_drop::run(
                n,
                &log,
                &run,
                &getenv("SPIRA_DB").unwrap_or_default(),
                &getenv("SPIRA_HOME_REPO").unwrap_or_else(|| "spira".into()),
                getenv_i64("SPIRA_DOLT_DROP_WINDOW_MINS", 5).max(1) as usize,
                getenv_i64("SPIRA_DOLT_DROP_PER_MIN", 30).max(1) as usize,
            );
        }
        "drift-check" => {
            let bdi = drift::BdiCfg::read(reg)?;
            drift::run(
                n,
                &drift::checkout_target(getenv("SPIRA_REPO"), getenv("SPIRA_RELEASE"))
                    .unwrap_or_default(),
                &reg("SPIRA_DB")?,
                &reg("SPIRA_HOME_REPO")?,
                &run,
                &bdi,
            );
        }
        "session-leftover-check" => return session_leftover(n, &run),
        other => return Err(format!("{other} is not one of CHECK 6's watchtower checks")),
    }
    Ok(format!("watchtower: {check} ran"))
}

fn throttle_check(n: i64, run: &Path) -> Result<(), String> {
    let (db, home_repo) = (reg("SPIRA_DB")?, reg("SPIRA_HOME_REPO")?);
    let cfg = throttle::Cfg {
        depth_at: reg_i64("SPIRA_QUEUE_THROTTLE_DEPTH_AT")?,
        release_at: reg_i64("SPIRA_QUEUE_THROTTLE_RELEASE_AT")?,
        stall_mins: reg_i64("SPIRA_QUEUE_THROTTLE_STALL_MINS")?,
    };
    let stamp = getenv("SPIRA_THROTTLE_STAMP")
        .map(PathBuf::from)
        .unwrap_or_else(|| run.join("queue-throttled"));
    let repo = queue_checkout()?;
    let land_ref = getenv("SPIRA_TC_LAND_REF").or_else(|| git::spira_landref(&repo));
    let override_off = reg("SPIRA_QUEUE_THROTTLE_OVERRIDE")? == "off";
    let ctx = throttle::Ctx {
        run,
        db: &db,
        home_repo: &home_repo,
        stamp: &stamp,
        override_off,
        repo: Some(&repo),
        land_ref: land_ref.as_deref(),
        bus: Default::default(),
    };
    throttle::run(n, &cfg, &ctx);
    Ok(())
}

fn lock_holders_check(n: i64, run: &Path) -> Result<String, String> {
    let stall_mins = reg_i64("SPIRA_QUEUE_THROTTLE_STALL_MINS")?;
    let repo = queue_checkout()?;
    let land_ref = getenv("SPIRA_TC_LAND_REF").or_else(|| git::spira_landref(&repo));
    let Some(depth) = throttle::compute_depth(Some(&repo), land_ref.as_deref()) else {
        return Ok(
            "watchtower: lock-holders-check skipped — spira-lc is unreachable, depth unknown"
                .into(),
        );
    };
    let since = throttle::minutes_since_last_landed(n);
    if depth == 0 || since.is_some_and(|m| m < stall_mins) {
        lock_holders::unstalled(run);
        return Ok(format!(
            "watchtower: lock-holders-check — no stall (depth={depth} since_land={}m)",
            throttle::disp(since)
        ));
    }
    let queue_dir = PathBuf::from(reg("SPIRA_QUEUE_DIR")?);
    let (db, home_repo) = (reg("SPIRA_DB")?, reg("SPIRA_HOME_REPO")?);
    let ctx = lock_holders::Ctx {
        run,
        queue_dir: &queue_dir,
        db: &db,
        home_repo: &home_repo,
        lc: &client()?,
    };
    lock_holders::run(
        &format!("depth {depth}, no landing for {}m", throttle::disp(since)),
        &ctx,
    );
    Ok("watchtower: lock-holders-check ran".into())
}

fn conditions_check(n: i64, run: &Path, carry: &mut probes::Carry) -> Result<String, String> {
    let releases = reg("SPIRA_RELEASES")?;
    let cfg = probes::Cfg {
        units: runtime::units::host(getenv("SPIRA_SYSTEMCTL").as_deref()),
        releases: (!releases.is_empty()).then_some(releases),
        keep: reg_i64("SPIRA_RELEASES_KEEP")?.max(1) as usize,
        store_slack: reg_i64("SPIRA_RELEASE_STORE_SLACK")?.max(0) as usize,
        unit_glob: reg("SPIRA_RELEASE_CURRENCY_UNITS")?,
        stale_release_secs: reg_i64("SPIRA_RELEASE_STALE_SECS")?,
        failed_runs: reg_i64("SPIRA_FAILED_UNIT_RUNS")?,
        oom_glob: getenv("SPIRA_OOM_UNITS").unwrap_or_else(|| "spira-*".into()),
        oom_hold_secs: getenv_i64("SPIRA_OOM_HOLD_SECS", 21600),
        tmp_path: getenv("SPIRA_TMP_PROBE_PATH").unwrap_or_else(|| system_paths::TMP.into()),
        tmp_floor_mib: getenv_i64("SPIRA_TMPFS_SHED_FREE_MIB", 6144),
        tmp_held_max_pct: reg_i64("SPIRA_TMPFS_HELD_MAX_PCT")?,
        meminfo_path: watchtower::process::meminfo_path()
            .to_string_lossy()
            .into_owned(),
        disk_floor_pct: reg_i64("SPIRA_DISK_FLOOR_PCT")?,
        disk_fill_hours: reg_i64("SPIRA_DISK_FILL_HOURS")?,
        disk_watch_paths: probes::watch_paths(
            run,
            &reg("SPIRA_DISK_WATCH_PATHS")?,
            &reg("SPIRA_DWARF_BUILD_BASE")?,
            &reg("SPIRA_HAND_TARGET_ROOTS")?,
            &reg("SPIRA_DOLT_DATA")?,
        ),
        disk_state: run.join("conditions").join("disk-fill.state"),
        psi_dir: getenv("SPIRA_PSI_DIR").unwrap_or_else(|| system_paths::PROC_PRESSURE.into()),
        psi_full_avg60: spira_config::process::cfg_parse::<f64>("SPIRA_PSI_FULL_AVG60")?,
        psi_sustain_secs: reg_i64("SPIRA_PSI_SUSTAIN_SECS")?,
        cgroups: runtime::usage::Roots::live(run),
        io_state: run.join("conditions").join("io-writers.state"),
    };
    let (db, home_repo) = (reg("SPIRA_DB")?, reg("SPIRA_HOME_REPO")?);
    let lc_bin = spira_store::lifecycle_row::lc_bin()?;
    let lc = client()?;
    let ctx = conditions::Ctx::new(
        run,
        &db,
        &home_repo,
        &lc,
        &lc_bin,
        reg_i64("SPIRA_CONDITIONS_MAX_FILE")?.max(1) as usize,
    );
    conditions::reconcile(n, &ctx, "release-currency", probes::release_currency(&cfg));
    conditions::reconcile(n, &ctx, "failing-units", probes::failing_units(&cfg, run));
    conditions::reconcile(n, &ctx, "oom-restarts", probes::oom_restarts(&cfg, n, run));
    conditions::reconcile(
        n,
        &ctx,
        "pressure",
        probes::pressure(&cfg, n, &mut carry.io),
    );
    conditions::reconcile(
        n,
        &ctx,
        "disk-room",
        probes::disk_room(&cfg, n, &mut carry.disk, &probes::read_fs),
    );
    conditions::reconcile(n, &ctx, "cold-overlap", probes::cold_overlap(&cfg, run));
    conditions::reconcile(n, &ctx, "release-store", probes::release_store(&cfg));
    let rowless = probes::RowlessCfg {
        lc: client()?,
        cap: getenv_i64("SPIRA_ROWLESS_CAP", 20).max(1) as usize,
        sustain_secs: getenv_i64("SPIRA_ROWLESS_SUSTAIN_SECS", 300),
        state: run.join("conditions").join("rowless.state"),
        full_secs: getenv_i64("SPIRA_ROWLESS_FULL_SWEEP_SECS", 3600).max(1),
    };
    conditions::reconcile(
        n,
        &ctx,
        "rowless-beads",
        probes::rowless_beads(&rowless, n, &mut carry.rowless),
    );
    let drift = probes::ContentDriftCfg {
        lc: client()?,
        slack: getenv_i64("SPIRA_CONTENT_DRIFT_SLACK", 10).max(0) as usize,
        sustain_secs: getenv_i64("SPIRA_CONTENT_DRIFT_SUSTAIN_SECS", 1800),
        state: run.join("conditions").join("content-drift.state"),
    };
    conditions::reconcile(n, &ctx, "content-drift", probes::content_drift(&drift));
    ctx.end_pass();
    if let Some(line) = publish_pressure(n, run, Path::new(&cfg.psi_dir)) {
        watchtower::log::log(&line);
    }
    watchtower::host_real::cfg_of(run, getenv("SPIRA_TMP_PROBE_PATH"), getenv("SPIRA_PSI_DIR"))
        .and_then(|c| watchtower::host_real::pass(n as u64, &c))
}

/// This process outlives its passes, so it keeps one publisher: it stays connected and
/// republishes the recorded band to a broker that comes back.
fn publish_pressure(n: i64, run: &Path, psi_dir: &Path) -> Option<String> {
    use watchtower::pressure_topic::{run_pass, Pressure};
    static PRESSURE: std::sync::OnceLock<Result<Pressure, String>> = std::sync::OnceLock::new();
    let held = PRESSURE.get_or_init(|| {
        Pressure::configured(
            run,
            &getenv("SPIRA_CGROUP_ROOT").unwrap_or_else(|| system_paths::SYS_FS_CGROUP.to_string()),
        )
        .inspect(Pressure::reconnect_recorded)
    });
    run_pass(
        held.as_ref(),
        psi_dir,
        &spira_config::process::cfg,
        n.max(0) as u64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-landing-merge-queue-12, UC-ops-detection-remediation-25
    #[test_id(tqzr3m8)]
    #[test]
    fn a_watch_key_moves_with_each_input_it_names_and_with_none_it_does_not() {
        let t = testkit::TempDir::new("tower-watch");
        let file = t.join("log");
        let rows = Watch {
            rows: true,
            files: vec![file.clone()],
            ..Watch::default()
        };
        let units = Watch {
            units: true,
            ..Watch::default()
        };
        let moved = |a: Moves, b: Moves, w: &Watch| w.moves_key(a) != w.moves_key(b);
        let base = Moves {
            rows: Some(1),
            units: 1,
        };
        assert!(
            moved(
                base,
                Moves {
                    rows: Some(2),
                    ..base
                },
                &rows
            ),
            "a row change moves a watch of rows"
        );
        assert!(
            !moved(base, Moves { units: 2, ..base }, &rows),
            "a unit move is not one a watch of rows decides from"
        );
        assert!(moved(base, Moves { units: 2, ..base }, &units));
        assert!(!moved(
            base,
            Moves {
                rows: Some(2),
                ..base
            },
            &units
        ));
        let before = rows.files_key();
        std::fs::write(&file, "a line").unwrap();
        assert_ne!(rows.files_key(), before, "a file written moves the key");
        assert_eq!(rows.files_key(), rows.files_key());
        assert_eq!(Watch::default().due(0).due_secs, 1);
        assert_eq!(Watch::default().due(1_000_000).due_secs, HOLD_SECS);
    }

    #[test_id(t1w3nzs)]
    #[test]
    fn the_session_leftover_answer_is_held_no_longer_than_every_other_check() {
        let t = testkit::TempDir::new("tower-leftover-watch");
        assert_eq!(
            watch("session-leftover-check", t.path()).unwrap().due_secs,
            HOLD_SECS
        );
    }

    #[test_id(tkoclr0)]
    #[test]
    fn the_slow_query_check_reads_the_configured_metrics_store_within_a_minute_of_no_file_moving() {
        let t = testkit::TempDir::new("tower-slow-query");
        let run_dir = t.path().display().to_string();
        let store = spira_otel::fixture::FakeStore::start();
        let toml = spira_config::process::fixture_toml(
            t.path(),
            &[
                ("SPIRA_RUN", &run_dir),
                ("SPIRA_METRICS_ENDPOINT", store.addr()),
            ],
        );
        let home = spira_config::process::fixture_home().display().to_string();
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_HOME", Some(&home)),
            ("SPIRA_RELEASE", None),
            ("SPIRA_SLOW_QUERY_LOG", None),
        ]);
        spira_config::process::with_fresh(|| {
            assert_eq!(watch("slow-query-check", t.path()).unwrap().due_secs, 60);
            run("slow-query-check", &Carry::default()).unwrap();
        })
        .unwrap();
        assert_eq!(store.export_requests(), 1);
    }

    #[test_id(t6qc5v9)]
    #[test]
    fn a_halted_world_skips_every_check() {
        let t = testkit::TempDir::new("tower-halted");
        let run_dir = t.path().display().to_string();
        let toml = spira_config::process::fixture_toml(t.path(), &[("SPIRA_RUN", &run_dir)]);
        let home = spira_config::process::fixture_home().display().to_string();
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_HOME", Some(&home)),
            ("SPIRA_RELEASE", None),
        ]);
        std::fs::write(t.path().join("world.halted"), "").unwrap();
        let carry = Carry::default();
        spira_config::process::with_fresh(|| {
            for check in CHECKS {
                assert_eq!(
                    run(check, &carry),
                    Ok(format!("watchtower: {check} skipped — world is halted"))
                );
            }
        })
        .unwrap();
    }

    #[test_id(t5uffpg)]
    #[test]
    fn the_queue_checks_read_the_home_repositorys_mapped_checkout_with_no_repo_in_the_environment()
    {
        let t = testkit::TempDir::new("tower-queue-checkout");
        let (run_dir, checkout, map) = (
            t.path().display().to_string(),
            t.join("mapped"),
            t.join("fixture.repos"),
        );
        let home = spira_config::process::fixture_home().display().to_string();
        let world = |row: &str| {
            std::fs::write(
                &map,
                format!(
                    "{row} | {} | queue.local | local/main |  |\n",
                    checkout.display()
                ),
            )
            .unwrap();
            spira_config::process::fixture_toml(
                t.path(),
                &[
                    ("SPIRA_RUN", &run_dir),
                    ("SPIRA_REPO_MAP", map.to_str().unwrap()),
                    ("SPIRA_HOME_REPO", "harness"),
                ],
            )
        };
        let toml = world("harness");
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_HOME", Some(&home)),
            ("SPIRA_RELEASE", None),
            ("SPIRA_REPO", None),
            ("SPIRA_REPO_MAP", None),
            ("SPIRA_HOME_REPO", None),
        ]);
        spira_config::process::with_fresh(|| {
            for check in ["throttle-check", "lock-holders-check"] {
                assert_eq!(
                    watch(check, t.path()).unwrap().refs,
                    std::slice::from_ref(&checkout),
                    "{check}"
                );
            }
        })
        .unwrap();
        world("elsewhere");
        spira_config::process::with_fresh(|| {
            for check in ["throttle-check", "lock-holders-check"] {
                let refused = run(check, &Carry::default()).unwrap_err();
                assert!(
                    refused.contains("no checkout for repository \"harness\""),
                    "{check}: {refused}"
                );
            }
        })
        .unwrap();
    }

    #[test_id(t0xq87v)]
    #[test]
    fn a_corrected_repo_map_row_ends_a_held_deploy_fault_answer() {
        let t = testkit::TempDir::new("tower-deploy-fault-watch");
        let (queue, map) = (t.join("queue"), t.join("fixture.repos"));
        std::fs::write(&map, "").unwrap();
        let toml = spira_config::process::fixture_toml(
            t.path(),
            &[
                ("SPIRA_QUEUE_DIR", queue.to_str().unwrap()),
                ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ],
        );
        let home = spira_config::process::fixture_home().display().to_string();
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_HOME", Some(&home)),
            ("SPIRA_RELEASE", None),
            ("SPIRA_REPO_MAP", None),
        ]);
        let w = spira_config::process::with_fresh(|| watch("deploy-fault-check", t.path()))
            .unwrap()
            .unwrap();
        let before = w.files_key();
        std::fs::write(&map, "spira | a | queue.local | local/main |  |\n").unwrap();
        assert_ne!(w.files_key(), before);
    }
}
