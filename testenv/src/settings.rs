//! Every knob the runner reads (DESIGN.md §2.5), per Ryan 2026-10-05: THE ONE SOURCE OF
//! CONFIG is the file `$SPIRA_TOML` names. A registered key (`spira/conf.d/<NAME>`) is read
//! exactly once, through `spira_config::process::cfg`/`cfg_parse`; a key the file does not
//! declare — or a resolution that fails outright — is a refusal naming the key, never a
//! Rust-side default. `Source` survives only for the names below that are NOT registered
//! config at all (bootstrap vars, per-invocation identity, test-only knobs): those still
//! read the environment directly, exactly as before.

use spira_config::process::{cfg, cfg_parse};
use spira_config::testenv_network::Network;
use spira_config::testenv_security::FixtureSecurity;
use std::path::PathBuf;

pub struct Source<'a> {
    pub env: &'a dyn Fn(&str) -> Option<String>,
}

impl Source<'_> {
    /// Non-empty environment value. Only ever used for a NON-registered name (see the
    /// module doc) — a registered key goes through `cfg`/`cfg_parse` instead.
    pub fn get(&self, env: &str) -> Option<String> {
        (self.env)(env).filter(|v| !v.is_empty())
    }

    /// Set at all in the environment, even empty (SPIRA_BATCH_SKIP_INSTALL semantics differ).
    pub fn env_raw(&self, env: &str) -> Option<String> {
        (self.env)(env)
    }

    fn num<T: std::str::FromStr>(&self, env: &str) -> Option<T> {
        self.get(env).and_then(|v| v.trim().parse().ok())
    }
}

/// A per-test deadline: seconds per period, and periods before the test is ended.
pub type Deadline = (u64, u64);

fn deadline(secs: &str, periods: &str) -> Result<Deadline, String> {
    let key = |k: &str| match cfg_parse::<u64>(k)? {
        0 => Err(format!("{k} must be a positive number")),
        n => Ok(n),
    };
    Ok((key(secs)?, key(periods)?))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub run: PathBuf,
    pub results_root: PathBuf,
    /// `SPIRA_RESULTS_KEEP_DAYS` / `SPIRA_RESULTS_PRUNE_MAX`: a results directory is created only after older ones are pruned.
    pub results_retention: spira_config::results_retention::Retention,
    pub verdicts: PathBuf,
    /// The resume store spec (`none`, `dir:<path>`, `s3://<bucket>/<prefix>`); unset is none.
    pub resume: Option<String>,
    /// A file each repo tier's status is also appended to, for the process that started the run.
    pub tier_events: Option<PathBuf>,
    pub verdict_ttl: u64,
    pub repeat_reason: Option<String>,
    /// 0 disables.
    pub suite_timeout: u64,
    pub suite_cap: u64,
    /// How long the unit tier's compile may run before it is cut as a hang
    /// (`SPIRA_TESTENV_BUILD_HANG_SECS`); the suite cap does not count it.
    pub build_hang_secs: u64,
    /// The gate's per-test deadlines of a unit run: `src/` tests, then `tests/` targets.
    pub unit_deadline: Deadline,
    pub integration_deadline: Deadline,
    pub gate_cap: u64,
    /// Runs admitted at once, host-wide; absent derives it from the host's cores.
    pub max_runs: u64,
    /// The most admission-slot waiting the cap excuses.
    pub slot_wait: u64,
    /// `SPIRA_TESTENV_RUN_SCOPE`: a run re-execs into its own scope whose `RuntimeMaxSec` is its cap.
    pub run_scope: bool,
    pub mem_per_suite_mib: i64,
    pub orphan_min_age: u64,
    pub orphan_prefix: String,
    pub exec_fault_threshold: usize,
    pub liveness_retries: u32,
    pub liveness_sleep: u64,
    pub instance: Option<String>,
    pub suite_dir: Option<PathBuf>,
    pub skip_install: bool,
    pub mail_cmd: Option<PathBuf>,
    pub incident_cmd: Option<PathBuf>,
    /// `SPIRA_SKULD_LABEL`: what a filed item carries to get its cover sheet.
    pub skuld_label: String,
    pub round_batch_id: Option<String>,
    pub round_members: u64,
    /// Set inside an ordinary pass: the fixture container is recorded under it.
    pub pass_home: Option<PathBuf>,
    pub run_id: String,
    /// Where the scratch and warm slots live (`SPIRA_TESTENV_SCRATCH_ROOT`); unset refuses.
    pub scratch_root: PathBuf,
    pub scratch_slots: usize,
    /// sp-yx0yu9: what a filtered unit run runs in (`SPIRA_TESTENV_UNIT_RUNNER`).
    pub unit_runner: crate::sandbox::Runner,
    /// The fixture network profile (`SPIRA_TESTENV_NETWORK`).
    pub testenv_network: Network,
    /// The fixture security arguments (`SPIRA_TESTENV_FIXTURE_SECURITY`).
    pub testenv_security: FixtureSecurity,
    /// sp-yx0yu9: where the sandbox keeps each branch's cargo target
    /// (`SPIRA_TESTENV_SANDBOX_TARGET_ROOT`); empty refuses a sandbox run.
    pub sandbox_target_root: String,
    /// The most idle branch targets the sandbox keeps (`SPIRA_TESTENV_SANDBOX_TARGET_KEEP`).
    pub sandbox_target_keep: usize,
    /// Task limit of each container testenv starts (`SPIRA_TESTENV_PIDS_LIMIT`).
    pub pids_limit: u64,
    /// `SPIRA_SCCACHE_DAV_ADDR` as configured; empty tells a tier of no shared cache.
    pub sccache_addr: String,
    /// sp-ejhs5j: another repository's warm target unused this many hours is removed
    /// (`SPIRA_TESTENV_FOREIGN_TARGET_IDLE_HOURS`; 0 = never).
    pub foreign_target_idle_hours: u64,
    /// DESIGN.md §11.2: warm slots tried under `--deadline` (0 = no warm path).
    pub warm_slots: usize,
    /// DESIGN.md D9: setup's share of `--deadline`, percent, clamped to 10..=90.
    pub setup_share: u64,
    /// DESIGN.md §11.2: how long a refill may wait for its slot and boot its spare.
    pub warm_boot_timeout: u64,
    pub landing_containers: Option<PathBuf>,
    pub spira_db: Option<String>,
    /// The Collector each run's `testenv.verdict` record is pushed to; empty sends none.
    pub otlp_endpoint: String,
}

/// Every key [`Settings::load`] refuses to start without, each an absolute path. A config a
/// testenv runs under must declare all of them — the test fixture included, since a round's
/// testenv reads it as its base layer.
pub const REQUIRED_PATHS: &[&str] = &[crate::worktree::SCRATCH_ROOT_KEY];

/// `declared` as the absolute path `key` must hold: unset or relative is a refusal naming the key.
pub fn required_path(key: &str, declared: &str) -> Result<PathBuf, String> {
    debug_assert!(
        REQUIRED_PATHS.contains(&key),
        "{key} is read as a required path but not listed in REQUIRED_PATHS"
    );
    let v = declared.trim();
    if v.is_empty() {
        return Err(format!(
            "{key} is not set: testenv refuses to start without it"
        ));
    }
    let p = PathBuf::from(v);
    if !p.is_absolute() {
        return Err(format!("{key} = {v:?} is not an absolute path"));
    }
    Ok(p)
}

fn max_runs(raw: &str) -> Result<u64, String> {
    raw.trim()
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("SPIRA_TESTENV_MAX_RUNS={raw:?} is not a positive number"))
}

/// Names the round a run belongs to.
pub const ROUND_BATCH_ID_ENV: &str = "SPIRA_ROUND_BATCH_ID";

impl Settings {
    /// What a warm spare is claimed and recorded as under this run's network profile.
    pub fn spare_tag(&self, image_tag: &str) -> crate::warm::SpareTag {
        crate::warm::SpareTag::new(image_tag, self.testenv_network, &self.testenv_security)
    }

    /// `now` names a local run (SPIRA_BATCH_RUN_ID / GITHUB_RUN_ID are not registered config
    /// — see the module doc — so this is still a plain parameter, not a `cfg` read).
    pub fn load(src: &Source, now: u64) -> Result<Settings, String> {
        let run = PathBuf::from(cfg("SPIRA_RUN")?);
        let path = |env: &str| src.get(env).map(PathBuf::from);
        let spira_db = cfg("SPIRA_DB")?;
        Ok(Settings {
            results_root: path("SPIRA_BATCH_RESULTS").unwrap_or_else(|| run.join("batch-results")),
            results_retention: spira_config::results_retention::Retention::from_config()?,
            resume: src
                .get("SPIRA_TESTENV_RESUME")
                .filter(|v| !v.trim().is_empty()),
            tier_events: src.get(gate::tier::EVENTS_ENV).map(PathBuf::from),
            verdicts: path("SPIRA_VERDICTS").unwrap_or_else(|| run.join("verdicts")),
            verdict_ttl: cfg_parse("SPIRA_VERDICT_TTL")?,
            repeat_reason: src.get("SPIRA_VERDICT_REPEAT_CONSIDERED"),
            suite_timeout: cfg_parse("SPIRA_SUITE_TIMEOUT")?,
            suite_cap: cfg_parse("SPIRA_TESTENV_SUITE_CAP")?,
            build_hang_secs: cfg_parse("SPIRA_TESTENV_BUILD_HANG_SECS")?,
            unit_deadline: deadline(
                "SPIRA_UNIT_TEST_DEADLINE_SECS",
                "SPIRA_UNIT_TEST_DEADLINE_PERIODS",
            )?,
            integration_deadline: deadline(
                "SPIRA_INTEGRATION_TEST_DEADLINE_SECS",
                "SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS",
            )?,
            gate_cap: cfg_parse("SPIRA_TESTENV_GATE_CAP")?,
            max_runs: max_runs(&cfg("SPIRA_TESTENV_MAX_RUNS")?)?,
            slot_wait: cfg_parse("SPIRA_TESTENV_SLOT_WAIT")?,
            run_scope: matches!(cfg("SPIRA_TESTENV_RUN_SCOPE")?.as_str(), "1" | "true"),
            mem_per_suite_mib: cfg_parse("SPIRA_BATCH_MEM_PER_SUITE_MIB")?,
            orphan_min_age: cfg_parse("SPIRA_BATCH_ORPHAN_MIN_AGE")?,
            orphan_prefix: src
                .get("SPIRA_BATCH_ORPHAN_PREFIX")
                .unwrap_or_else(|| "spira-batch-".into()),
            exec_fault_threshold: src
                .num("SPIRA_BATCH_EXEC_FAULT_THRESHOLD")
                .unwrap_or(5)
                .max(1),
            liveness_retries: src.num("SPIRA_BATCH_LIVENESS_RETRIES").unwrap_or(3).max(1),
            liveness_sleep: src.num("SPIRA_BATCH_LIVENESS_SLEEP").unwrap_or(3),
            instance: src.get("SPIRA_BATCH_INSTANCE"),
            suite_dir: path("SPIRA_BATCH_SUITE_DIR"),
            skip_install: src
                .env_raw("SPIRA_BATCH_SKIP_INSTALL")
                .is_some_and(|v| !v.is_empty()),
            mail_cmd: path("SPIRA_BATCH_MAIL_CMD"),
            incident_cmd: path("SPIRA_BATCH_INCIDENT_CMD"),
            skuld_label: cfg("SPIRA_SKULD_LABEL")?,
            round_batch_id: src.get(ROUND_BATCH_ID_ENV),
            round_members: src.num("SPIRA_ROUND_MEMBERS").unwrap_or(0),
            pass_home: path(spira_config::pass_fixtures::PASS_HOME_ENV),
            run_id: src
                .get("GITHUB_RUN_ID")
                .or_else(|| src.get("SPIRA_BATCH_RUN_ID"))
                .unwrap_or_else(|| format!("local-{now}")),
            unit_runner: crate::sandbox::Runner::parse(&cfg("SPIRA_TESTENV_UNIT_RUNNER")?)
                .map_err(|e| format!("SPIRA_TESTENV_UNIT_RUNNER {e}"))?,
            testenv_network: Network::declared()?,
            testenv_security: FixtureSecurity::declared()?,
            sandbox_target_root: cfg("SPIRA_TESTENV_SANDBOX_TARGET_ROOT")?,
            sandbox_target_keep: cfg_parse("SPIRA_TESTENV_SANDBOX_TARGET_KEEP")?,
            pids_limit: cfg_parse("SPIRA_TESTENV_PIDS_LIMIT")?,
            sccache_addr: cfg(spira_config::build::STORE_ADDR_ENV)?,
            foreign_target_idle_hours: cfg_parse("SPIRA_TESTENV_FOREIGN_TARGET_IDLE_HOURS")?,
            scratch_root: crate::worktree::scratch_root(&cfg(crate::worktree::SCRATCH_ROOT_KEY)?)?,
            scratch_slots: src.num("SPIRA_TESTENV_SCRATCH_SLOTS").unwrap_or(4),
            warm_slots: src.num("SPIRA_TESTENV_WARM_SLOTS").unwrap_or(3),
            setup_share: src
                .num("SPIRA_TESTENV_SETUP_SHARE")
                .unwrap_or(50u64)
                .clamp(10, 90),
            warm_boot_timeout: src
                .num("SPIRA_TESTENV_WARM_BOOT_TIMEOUT")
                .unwrap_or(600u64)
                .max(1),
            landing_containers: path("SPIRA_LANDING_CONTAINERS"),
            spira_db: Some(spira_db).filter(|v| !v.is_empty()),
            otlp_endpoint: cfg("SPIRA_OTEL_COLLECTOR_ENDPOINT")?,
            run,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A non-registered-key Source, standing in for the environment: the only thing
    /// `Settings::load` still reads directly. Every REGISTERED key now goes through
    /// `cfg`/`cfg_parse`, which resolve from spira-config's own per-process cache — not
    /// something a unit test can drive per-case, so that part of `load` is exercised by
    /// spira-config's own tests and by the pure helpers below, not here.
    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| m.get(k).cloned()
    }

    /// A round VM's testenv reads `spira/testlib/complete.toml` as its base layer, so a required
    /// key the fixture leaves empty refuses every round before any suite runs.
    #[test_id(t2ffvl6)]
    #[test]
    fn the_complete_fixture_declares_every_required_path() {
        let fixture = spira_config::resolve::locate_home_for_process()
            .unwrap()
            .join("testlib/complete.toml");
        let doc: toml::Value = std::fs::read_to_string(&fixture).unwrap().parse().unwrap();
        for key in REQUIRED_PATHS {
            let bare = key
                .strip_prefix("SPIRA_")
                .unwrap_or(key)
                .to_ascii_lowercase();
            let v = doc["spira"]
                .get(&bare)
                .and_then(toml::Value::as_str)
                .unwrap_or_default();
            assert!(
                required_path(key, v).is_ok(),
                "complete.toml: {bare} = {v:?} — {}",
                required_path(key, v).unwrap_err()
            );
        }
    }

    #[test_id(t4mr1rn)]
    #[test]
    fn a_required_path_refuses_empty_and_relative_naming_its_key() {
        for v in ["", "  ", "rel/dir"] {
            let e = required_path(crate::worktree::SCRATCH_ROOT_KEY, v).unwrap_err();
            assert!(e.contains("SPIRA_TESTENV_SCRATCH_ROOT"), "{e}");
        }
    }

    #[test_id(t88ac1h)]
    #[test]
    fn the_run_ceiling_is_a_stated_number_and_an_empty_one_is_refused_by_name() {
        assert_eq!(max_runs("4"), Ok(4));
        for v in ["", " ", "0", "many"] {
            let e = max_runs(v).unwrap_err();
            assert!(e.contains("SPIRA_TESTENV_MAX_RUNS"), "{v:?}: {e}");
        }
    }

    #[test_id(tbxx0v0)]
    #[test]
    fn run_id_prefers_github_then_explicit() {
        let src = Source {
            env: &env(&[("GITHUB_RUN_ID", "77"), ("SPIRA_BATCH_RUN_ID", "x")]),
        };
        let run_id = src
            .get("GITHUB_RUN_ID")
            .or_else(|| src.get("SPIRA_BATCH_RUN_ID"))
            .unwrap_or_else(|| "local-1000".into());
        assert_eq!(run_id, "77");

        let src = Source {
            env: &env(&[("SPIRA_BATCH_RUN_ID", "x")]),
        };
        let run_id = src
            .get("GITHUB_RUN_ID")
            .or_else(|| src.get("SPIRA_BATCH_RUN_ID"))
            .unwrap_or_else(|| "local-1000".into());
        assert_eq!(run_id, "x");
    }

    #[test_id(t6njqyd)]
    #[test]
    fn skip_install_needs_a_non_empty_value() {
        let src = Source {
            env: &env(&[("SPIRA_BATCH_SKIP_INSTALL", "1")]),
        };
        assert!(src
            .env_raw("SPIRA_BATCH_SKIP_INSTALL")
            .is_some_and(|v| !v.is_empty()));

        let src = Source {
            env: &env(&[("SPIRA_BATCH_SKIP_INSTALL", "")]),
        };
        assert!(!src
            .env_raw("SPIRA_BATCH_SKIP_INSTALL")
            .is_some_and(|v| !v.is_empty()));
    }
}
