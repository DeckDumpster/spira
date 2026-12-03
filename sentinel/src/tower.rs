//! CHECK 6's twelve watchtower detectors: each one's `watchtower` library entry, its
//! configuration read through the one config door. A key that does not resolve refuses that
//! one check naming the key, never the process. A halted world skips every check but
//! `load-fence`.

use std::path::{Path, PathBuf};

use watchtower::process::{getenv, getenv_i64};
use watchtower::{conditions, czar_outcome, deploy_fault, dolt_drop, drift, git, load_fence, lock_holders, pr_stall, probes, release_skew, sccache_wedge, slow_query, throttle};

/// The checks, in the order CHECK 6 ran them (`dispatch.rs`).
pub const CHECKS: [&str; 12] = ["throttle-check", "czar-outcome-check", "pr-stall-check", "lock-holders-check", "release-skew-check", "deploy-fault-check", "sccache-wedge-check", "load-fence-check", "conditions-check", "slow-query-check", "dolt-drop-check", "drift-check"];

fn reg(k: &str) -> Result<String, String> {
    spira_config::process::cfg(k)
}

fn reg_i64(k: &str) -> Result<i64, String> {
    spira_config::process::cfg_parse::<i64>(k)
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn client() -> Result<spira_store::lc_call::LcClient, String> {
    spira_store::lc_call::LcClient::configured()
}

/// What the checks keep from pass to pass, held by the process that runs them.
pub type Carry = std::sync::Mutex<probes::Carry>;

/// One check, by its CHECKS name; `Ok` names what ran.
pub fn run(check: &str, carry: &Carry) -> Result<String, String> {
    let run = PathBuf::from(reg("SPIRA_RUN")?);
    if check != "load-fence-check" && run.join("world.halted").is_file() {
        return Ok(format!("watchtower: {check} skipped — world is halted"));
    }
    let n = now();
    match check {
        "throttle-check" => throttle_check(n, &run)?,
        "czar-outcome-check" => {
            let cfg = czar_outcome::Cfg { outcome_mins: reg_i64("SPIRA_CZAR_OUTCOME_MINS")?, unclaimed_mins: reg_i64("SPIRA_CZAR_UNCLAIMED_MINS")?, label: reg("SPIRA_CZAR_LABEL")?, lookback_hours: reg_i64("SPIRA_CZAR_OUTCOME_LOOKBACK_HOURS")? };
            czar_outcome::run(n, &client()?, &run, &reg("SPIRA_DB")?, &reg("SPIRA_HOME_REPO")?, &cfg);
        }
        "pr-stall-check" => {
            let cfg = pr_stall::Cfg::from_mins(reg_i64("SPIRA_PR_STALL_MINS")?);
            pr_stall::run(n, &run, &reg("SPIRA_DB")?, &reg("SPIRA_HOME_REPO")?, &cfg);
        }
        "lock-holders-check" => return lock_holders_check(n, &run),
        "release-skew-check" => {
            let cfg = release_skew::Cfg { systemctl: getenv("SPIRA_SYSTEMCTL"), max_secs: getenv_i64("SPIRA_RELEASE_SKEW_MAX_SECS", 3600), dwarf_max_secs: getenv_i64("SPIRA_RELEASE_SKEW_DWARF_MAX_SECS", 14400) };
            release_skew::run(n, &run, &reg("SPIRA_DB")?, &reg("SPIRA_HOME_REPO")?, &cfg);
        }
        "deploy-fault-check" => {
            let release_bin = match getenv("SPIRA_RELEASE_BIN") {
                Some(b) => b,
                None => spira_config::release_env::tool("release")?,
            };
            let cfg = deploy_fault::Cfg { release_bin, repo: getenv("SPIRA_REPO").unwrap_or_default(), retry_secs: getenv_i64("SPIRA_DEPLOY_FAULT_RETRY_SECS", 1800), build_timeout_secs: getenv_i64("SPIRA_DEPLOY_FAULT_BUILD_TIMEOUT", 1800).max(1) as u64, releases: reg("SPIRA_RELEASES").ok().filter(|r| !r.is_empty()).map(PathBuf::from) };
            deploy_fault::run(n, &PathBuf::from(reg("SPIRA_QUEUE_DIR")?), &run, &reg("SPIRA_DB")?, &reg("SPIRA_HOME_REPO")?, &cfg);
        }
        "sccache-wedge-check" => {
            let cfg = sccache_wedge::Cfg { sccache: getenv("SPIRA_SCCACHE_BIN").unwrap_or_else(|| "sccache".into()), stale_secs: getenv_i64("SPIRA_SCCACHE_WEDGE_MINS", 10) * 60, cmd_timeout_secs: getenv_i64("SPIRA_SCCACHE_CMD_TIMEOUT", 30).max(1) as u64, units: runtime::units::host(getenv("SPIRA_SYSTEMCTL").as_deref()), cgroup_root: getenv("SPIRA_CGROUP_ROOT").unwrap_or_else(|| system_paths::SYS_FS_CGROUP.to_string()) };
            sccache_wedge::run(n, &run, &reg("SPIRA_DB")?, &reg("SPIRA_HOME_REPO")?, &cfg, &mut carry.lock().unwrap_or_else(|e| e.into_inner()).sccache);
        }
        "load-fence-check" => {
            let cfg = load_fence::Cfg {
                comms: getenv("SPIRA_LOAD_FENCE_COMMS").unwrap_or_else(|| load_fence::DEFAULT_COMMS.to_string()).split_whitespace().map(String::from).collect(),
                owner_mark: getenv("SPIRA_LOAD_FENCE_OWNER_MARK").unwrap_or_else(|| load_fence::DEFAULT_OWNER_MARK.to_string()),
            };
            load_fence::run(Path::new(system_paths::PROC), &cfg);
        }
        "conditions-check" => return Ok(format!("watchtower: conditions-check ran; {}", conditions_check(n, &run, &mut carry.lock().unwrap_or_else(|e| e.into_inner()))?)),
        "slow-query-check" => {
            let log = getenv("SPIRA_SLOW_QUERY_LOG").map(PathBuf::from).unwrap_or_else(|| run.join("slow-queries.log"));
            let threshold_ms = reg("SPIRA_SLOW_QUERY_MS")?.trim().parse::<u64>().map_err(|e| format!("SPIRA_SLOW_QUERY_MS: {e}"))?;
            slow_query::run(n, &run, &log, &reg("SPIRA_DB")?, &reg("SPIRA_HOME_REPO")?, threshold_ms);
        }
        "dolt-drop-check" => {
            let log = getenv("SPIRA_DOLT_LOG").map(PathBuf::from).unwrap_or_else(|| run.join("dolt-beads.log"));
            dolt_drop::run(&log, &run, &getenv("SPIRA_DB").unwrap_or_default(), &getenv("SPIRA_HOME_REPO").unwrap_or_else(|| "spira".into()), getenv_i64("SPIRA_DOLT_DROP_WINDOW_MINS", 5).max(1) as usize, getenv_i64("SPIRA_DOLT_DROP_PER_MIN", 30).max(1) as usize);
        }
        "drift-check" => {
            let bdi = drift::BdiCfg::read(reg)?;
            drift::run(n, &drift::checkout_target(getenv("SPIRA_REPO"), getenv("SPIRA_RELEASE")).unwrap_or_default(), &reg("SPIRA_DB")?, &reg("SPIRA_HOME_REPO")?, &run, &bdi);
        }
        other => return Err(format!("{other} is not one of CHECK 6's watchtower checks")),
    }
    Ok(format!("watchtower: {check} ran"))
}

fn throttle_check(n: i64, run: &Path) -> Result<(), String> {
    let (db, home_repo) = (reg("SPIRA_DB")?, reg("SPIRA_HOME_REPO")?);
    let cfg = throttle::Cfg { depth_at: reg_i64("SPIRA_QUEUE_THROTTLE_DEPTH_AT")?, release_at: reg_i64("SPIRA_QUEUE_THROTTLE_RELEASE_AT")?, stall_mins: reg_i64("SPIRA_QUEUE_THROTTLE_STALL_MINS")? };
    let stamp = getenv("SPIRA_THROTTLE_STAMP").map(PathBuf::from).unwrap_or_else(|| run.join("queue-throttled"));
    let repo = getenv("SPIRA_TC_REPO").or_else(|| getenv("SPIRA_REPO"));
    let land_ref = getenv("SPIRA_TC_LAND_REF").or_else(|| repo.as_deref().and_then(git::spira_landref));
    let override_off = reg("SPIRA_QUEUE_THROTTLE_OVERRIDE")? == "off";
    let ctx = throttle::Ctx { run, db: &db, home_repo: &home_repo, stamp: &stamp, override_off, repo: repo.as_deref(), land_ref: land_ref.as_deref() };
    throttle::run(n, &cfg, &ctx);
    Ok(())
}

fn lock_holders_check(n: i64, run: &Path) -> Result<String, String> {
    let stall_mins = reg_i64("SPIRA_QUEUE_THROTTLE_STALL_MINS")?;
    let repo = getenv("SPIRA_TC_REPO").or_else(|| getenv("SPIRA_REPO"));
    let land_ref = getenv("SPIRA_TC_LAND_REF").or_else(|| repo.as_deref().and_then(git::spira_landref));
    let Some(depth) = throttle::compute_depth(repo.as_deref(), land_ref.as_deref()) else {
        return Ok("watchtower: lock-holders-check skipped — spira-lc is unreachable, depth unknown".into());
    };
    let since = throttle::minutes_since_last_landed(n);
    if depth == 0 || since.is_some_and(|m| m < stall_mins) {
        lock_holders::unstalled(run);
        return Ok(format!("watchtower: lock-holders-check — no stall (depth={depth} since_land={}m)", throttle::disp(since)));
    }
    let queue_dir = PathBuf::from(reg("SPIRA_QUEUE_DIR")?);
    let (db, home_repo) = (reg("SPIRA_DB")?, reg("SPIRA_HOME_REPO")?);
    let ctx = lock_holders::Ctx { run, queue_dir: &queue_dir, db: &db, home_repo: &home_repo };
    lock_holders::run(&format!("depth {depth}, no landing for {}m", throttle::disp(since)), &ctx);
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
        meminfo_path: watchtower::process::meminfo_path().to_string_lossy().into_owned(),
        disk_floor_pct: reg_i64("SPIRA_DISK_FLOOR_PCT")?,
        disk_fill_hours: reg_i64("SPIRA_DISK_FILL_HOURS")?,
        disk_watch_paths: probes::watch_paths(run, &reg("SPIRA_DISK_WATCH_PATHS")?, &reg("SPIRA_DWARF_BUILD_BASE")?, &reg("SPIRA_HAND_TARGET_ROOTS")?, &reg("SPIRA_DOLT_DATA")?),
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
    let ctx = conditions::Ctx::new(run, &db, &home_repo, &lc, &lc_bin, reg_i64("SPIRA_CONDITIONS_MAX_FILE")?.max(1) as usize);
    conditions::reconcile(n, &ctx, "release-currency", probes::release_currency(&cfg));
    conditions::reconcile(n, &ctx, "failing-units", probes::failing_units(&cfg, run));
    conditions::reconcile(n, &ctx, "oom-restarts", probes::oom_restarts(&cfg, n, run));
    conditions::reconcile(n, &ctx, "pressure", probes::pressure(&cfg, n, &mut carry.io));
    conditions::reconcile(n, &ctx, "disk-room", probes::disk_room(&cfg, n, &mut carry.disk, &probes::read_fs));
    conditions::reconcile(n, &ctx, "cold-overlap", probes::cold_overlap(&cfg, run));
    conditions::reconcile(n, &ctx, "release-store", probes::release_store(&cfg));
    let rowless = probes::RowlessCfg { lc: client()?, cap: getenv_i64("SPIRA_ROWLESS_CAP", 20).max(1) as usize, sustain_secs: getenv_i64("SPIRA_ROWLESS_SUSTAIN_SECS", 300), state: run.join("conditions").join("rowless.state"), full_secs: getenv_i64("SPIRA_ROWLESS_FULL_SWEEP_SECS", 3600).max(1) };
    conditions::reconcile(n, &ctx, "rowless-beads", probes::rowless_beads(&rowless, n, &mut carry.rowless));
    let drift = probes::ContentDriftCfg { lc: client()?, slack: getenv_i64("SPIRA_CONTENT_DRIFT_SLACK", 10).max(0) as usize, sustain_secs: getenv_i64("SPIRA_CONTENT_DRIFT_SUSTAIN_SECS", 1800), state: run.join("conditions").join("content-drift.state") };
    conditions::reconcile(n, &ctx, "content-drift", probes::content_drift(&drift));
    ctx.end_pass();
    if let Some(line) = publish_pressure(n, run, Path::new(&cfg.psi_dir)) {
        watchtower::log::log(&line);
    }
    watchtower::host_real::cfg_of(run, getenv("SPIRA_TMP_PROBE_PATH"), getenv("SPIRA_PSI_DIR")).and_then(|c| watchtower::host_real::pass(n as u64, &c, run))
}

/// This process outlives its passes, so it keeps one publisher: it stays connected and
/// republishes the recorded band to a broker that comes back.
fn publish_pressure(n: i64, run: &Path, psi_dir: &Path) -> Option<String> {
    use watchtower::pressure_topic::{run_pass, Pressure};
    static PRESSURE: std::sync::OnceLock<Result<Pressure, String>> = std::sync::OnceLock::new();
    let held = PRESSURE.get_or_init(|| Pressure::configured(run).inspect(Pressure::reconnect_recorded));
    run_pass(held.as_ref(), psi_dir, &spira_config::process::cfg, n.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-landing-merge-queue-12, UC-ops-detection-remediation-25
    #[test_id(tlmjmc7)]
    #[test]
    fn a_halted_world_skips_every_check_but_the_load_fence() {
        let t = testkit::TempDir::new("tower-halted");
        let run_dir = t.path().display().to_string();
        let toml = spira_config::process::fixture_toml(t.path(), &[("SPIRA_RUN", &run_dir)]);
        let home = spira_config::process::fixture_home().display().to_string();
        // No process carries this name, so the load fence touches nothing.
        let _env = testkit::env(&[("SPIRA_TOML", toml.to_str()), ("SPIRA_HOME", Some(&home)), ("SPIRA_RELEASE", None), ("SPIRA_LOAD_FENCE_COMMS", Some("no-such-comm"))]);
        std::fs::write(t.path().join("world.halted"), "").unwrap();
        let carry = Carry::default();
        spira_config::process::with_fresh(|| {
            for check in CHECKS.iter().filter(|c| **c != "load-fence-check") {
                assert_eq!(run(check, &carry), Ok(format!("watchtower: {check} skipped — world is halted")));
            }
            assert_eq!(run("load-fence-check", &carry), Ok("watchtower: load-fence-check ran".to_string()));
        })
        .unwrap();
    }
}
