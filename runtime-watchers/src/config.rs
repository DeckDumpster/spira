//! The pinned config of every watcher row, read once at start from the keys each declares.

use crate::bead_sweep::BeadSweep;
use crate::brain_dirty::BrainDirty;
use crate::claim_count::ClaimCount;
use crate::cr_cadence::CrCadence;
use crate::deploy_verdict::DeployVerdict;
use crate::design_asks::DesignAsks;
use crate::forge::Forge;
use crate::overrides::Overrides;
use crate::publish_backlog::PublishBacklog;
use crate::readiness_dependents::ReadinessDependents;
use crate::reconciler::Reconciler;
use crate::flow_watch::ReconcilerFlow;
use crate::supersede_duty::SupersedeDuty;
use crate::writer_grants::WriterGrants;

/// Every watcher row's config, and the forge client the rows that read pull requests share.
#[derive(Clone, Debug, PartialEq)]
pub struct WatcherConfigs {
    pub deploy_verdict: DeployVerdict,
    pub cr_cadence: CrCadence,
    pub forge: Forge,
    pub design_asks: DesignAsks,
    pub brain_dirty: BrainDirty,
    pub writer_grants: WriterGrants,
    pub supersede_duty: SupersedeDuty,
    pub claim_count: ClaimCount,
    pub bead_sweep: BeadSweep,
    pub publish_backlog: PublishBacklog,
    pub overrides: Overrides,
    pub readiness_dependents: ReadinessDependents,
    pub reconciler_flow: ReconcilerFlow,
    pub reconciler: Reconciler,
}

pub type Get<'a> = &'a dyn Fn(&str) -> Result<String, String>;

/// What a task reads its pinned config through: the host's lookup, and the facts it adds.
pub struct Read<'a> {
    pub get: Get<'a>,
    pub home_repo: String,
    pub run_dir: std::path::PathBuf,
}

fn positive<T: std::str::FromStr + PartialOrd + Default>(get: Get, key: &str) -> Result<T, String> {
    let raw = get(key)?;
    raw.trim()
        .parse::<T>()
        .ok()
        .filter(|v| *v > T::default())
        .ok_or_else(|| format!("{key} must be a positive integer, got {raw:?}"))
}

impl WatcherConfigs {
    /// Reads every row's keys through `get`; `home_repo` and `run_dir` are the host's.
    pub fn read(
        get: Get,
        home_repo: &str,
        run_dir: &std::path::Path,
    ) -> Result<WatcherConfigs, String> {
        let home_repo = home_repo.to_string();
        let run_dir = run_dir.to_path_buf();
        let secs = |key: &str| -> Result<u64, String> { positive(get, key) };
        let deploy_verdict = DeployVerdict {
            deploy_giveup_secs: secs("SPIRA_PR_DEPLOY_GIVEUP")?,
        };
        let cr_cadence = CrCadence {
            interval_ms: secs("SPIRA_RUNTIME_CR_CADENCE_SECS")? * 1000,
            stale_days: secs("SPIRA_CR_STALE_DAYS")?,
        };
        let forge = Forge {
            api: get("SPIRA_GH_API")?,
            token: get("SPIRA_BROKER_GH_TOKEN")?,
            gh_config_dir: get("SPIRA_BROKER_GH_CONFIG_DIR")?,
            gh: get("SPIRA_GH")?,
            metrics_endpoint: Some(get("SPIRA_METRICS_ENDPOINT")?).filter(|e| !e.trim().is_empty()),
            ..Forge::default()
        };
        let design_asks = DesignAsks {
            interval_ms: secs("SPIRA_RUNTIME_DESIGN_ASKS_SECS")? * 1000,
        };
        let brain_dirty = BrainDirty {
            interval_ms: secs("SPIRA_RUNTIME_BRAIN_DIRTY_SECS")? * 1000,
            age_secs: secs("SPIRA_BRAIN_DIRTY_AGE")?,
        };
        let writer_grants = WriterGrants {
            interval_ms: secs("SPIRA_RUNTIME_WRITER_GRANTS_SECS")? * 1000,
        };
        let supersede_duty = SupersedeDuty {
            interval_ms: secs("SPIRA_RUNTIME_SUPERSEDE_DUTY_SECS")? * 1000,
        };
        let claim_count = ClaimCount {
            interval_ms: secs("SPIRA_RUNTIME_CLAIM_COUNT_SECS")? * 1000,
            every: positive(get, "SPIRA_CLAIM_PAGE_EVERY")?,
        };
        let bead_sweep = BeadSweep {
            interval_ms: secs("SPIRA_RUNTIME_BEAD_SWEEP_SECS")? * 1000,
            ask_label: get("SPIRA_ASK_LABEL")?,
            home_repo: home_repo.clone(),
            hold_min: secs("SPIRA_BEAD_SWEEP_HOLD_MIN")?,
            rework_min: secs("SPIRA_BEAD_SWEEP_REWORK_MIN")?,
            cert_min: secs("SPIRA_BEAD_SWEEP_CERT_MIN")?,
            wait_min: secs("SPIRA_BEAD_SWEEP_WAIT_MIN")?,
            batch_min: secs("SPIRA_BEAD_SWEEP_BATCH_MIN")?,
            stop_review_secs: secs("SPIRA_SCOPED_STOP_REVIEW_SECS")?,
        };
        let publish_backlog = PublishBacklog {
            interval_ms: secs("SPIRA_RUNTIME_PUBLISH_BACKLOG_SECS")? * 1000,
            recheck_ms: secs("SPIRA_RUNTIME_PUBLISH_BACKLOG_RECHECK_SECS")? * 1000,
            max_count: get("SPIRA_LOCAL_BACKLOG_COUNT")?
                .trim()
                .parse()
                .map_err(|_| {
                    "SPIRA_LOCAL_BACKLOG_COUNT must be a non-negative integer".to_string()
                })?,
            max_age_secs: get("SPIRA_LOCAL_BACKLOG_AGE")?
                .trim()
                .parse()
                .map_err(|_| {
                    "SPIRA_LOCAL_BACKLOG_AGE must be a non-negative integer".to_string()
                })?,
        };
        let hours = |key: &str| -> Result<f64, String> {
            get(key)?
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|h| h.is_finite() && *h > 0.0)
                .ok_or_else(|| format!("{key} must be a positive number of hours"))
        };
        let reconciler_flow = ReconcilerFlow {
            look_gap_ms: secs("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS")? * 1000,
            window_hours: hours("SPIRA_FLOW_WINDOW_HOURS")?,
            baseline_hours: hours("SPIRA_FLOW_BASELINE_HOURS")?,
            grace_secs: get("SPIRA_FLOW_GRACE_SECS")?
                .trim()
                .parse()
                .map_err(|_| "SPIRA_FLOW_GRACE_SECS must be a non-negative integer".to_string())?,
            unobservable_grace_secs: get("SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS")?
                .trim()
                .parse()
                .map_err(|_| {
                    "SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS must be a non-negative integer".to_string()
                })?,
            rework_window_hours: hours("SPIRA_FLOW_REWORK_WINDOW_HOURS")?,
            sentinel_timer_secs: secs("SPIRA_FLOW_SENTINEL_PERIOD_SECS")?,
            shadow_kinds: get("SPIRA_RECONCILER_SHADOW_KINDS")?
                .split_whitespace()
                .map(String::from)
                .collect(),
        };
        let values: std::collections::BTreeMap<String, String> = reconciler::Config::KEYS
            .iter()
            .chain(&[
                "SPIRA_RUNES",
                "SPIRA_STRANDED_RUNNER_MIN_AGE",
                "SPIRA_LC_PASSWORD_FILE",
            ])
            .map(|k| Ok((k.to_string(), get(k)?)))
            .collect::<Result<_, String>>()?;
        reconciler::Config::from_lookup(
            &|k| values.get(k).cloned().ok_or_else(|| format!("{k} unknown")),
            reconciler::Seams::bare(),
            run_dir.clone(),
            String::new(),
            0,
            String::new(),
        )?;
        let reconciler = Reconciler {
            values,
            home: String::new(),
            stranded_min_age_ms: secs("SPIRA_STRANDED_RUNNER_MIN_AGE")? * 1000,
        };
        let overrides = Overrides {
            interval_ms: secs("SPIRA_RUNTIME_OVERRIDES_SECS")? * 1000,
        };
        let readiness_dependents = ReadinessDependents {
            interval_ms: secs("SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS")? * 1000,
        };
        Ok(WatcherConfigs {
            deploy_verdict,
            cr_cadence,
            forge,
            design_asks,
            brain_dirty,
            writer_grants,
            supersede_duty,
            claim_count,
            bead_sweep,
            publish_backlog,
            overrides,
            readiness_dependents,
            reconciler_flow,
            reconciler,
        })
    }
}
