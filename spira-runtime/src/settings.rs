//! Read once at start, then never again: a running service whose config file changes keeps the
//! values it started with until it is restarted.

use std::path::PathBuf;

use spira_config::process::cfg;

use crate::forge::Forge;
use crate::watchers::bead_sweep::BeadSweep;
use crate::watchers::brain_dirty::BrainDirty;
use crate::watchers::claim_count::ClaimCount;
use crate::watchers::cr_cadence::CrCadence;
use crate::watchers::deploy_verdict::DeployVerdict;
use crate::watchers::design_asks::DesignAsks;
use crate::watchers::overrides::Overrides;
use crate::watchers::publish_backlog::PublishBacklog;
use crate::watchers::readiness_dependents::ReadinessDependents;
use crate::watchers::reconciler::Reconciler;
use crate::watchers::reconciler_flow::ReconcilerFlow;
use crate::watchers::supersede_duty::SupersedeDuty;
use crate::watchers::writer_grants::WriterGrants;
use crate::world::World;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub heartbeat_url: String,
    pub heartbeat_secs: u64,
    pub stall_limit: u32,
    /// Seconds between the engine's in-process sweeps for a store change nobody was told of.
    pub sweep_secs: u64,
    /// How long a reconciler row may go without a pass of any cause before it looks anyway.
    pub reconciler_backstop_secs: u64,
    /// The row engine's step budget, handoff limit, grace and backstop, from its four keys.
    pub reconciler_table: reconciler_engine::table::EngineConfig,
    /// The rows the engine runs; none is registered by the service itself.
    pub reconciler_rows: crate::row_host::RowSource,
    /// The topic filters the rows declare, which the `topic.changed` source subscribes to.
    pub topics: Vec<String>,
    pub metrics_endpoint: Option<String>,
    pub run_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub lc_socket: PathBuf,
    /// Where every event is shipped; required, so a runtime that could not ship refuses to start.
    pub victorialogs_url: String,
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
    pub world: World,
    pub task_modes: std::collections::BTreeMap<String, runtime::Mode>,
    pub control_socket: PathBuf,
    /// The unit backend, as the config names it; `runtime::units::from_value` refuses an unknown one.
    pub units: String,
    /// Effects of each class running at once (S3).
    pub pool_caps: runtime::pools::PoolCaps,
    /// Every key a row of `tasks::all()` declares, with the value `from_lookup` read for it: what
    /// a row's `build` pins, so a task is built from the `Settings` it is handed and never reaches
    /// for the process's config itself.
    pub task_config: std::collections::BTreeMap<String, String>,
}

impl task_kernel::Settings for Settings {
    fn task_config(&self) -> &std::collections::BTreeMap<String, String> {
        &self.task_config
    }

    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn repo_map(&self) -> &std::path::Path {
        &self.world.repo_map
    }

    fn wiki(&self) -> &std::path::Path {
        &self.world.wiki
    }

    fn observing(&self, task: &str) -> bool {
        self.task_modes.get(task) == Some(&runtime::Mode::Observe)
    }
}

/// Every class's cap, each a positive integer; a container cap over the host run ceiling refuses
/// rather than being clamped, so the configured number is the one in force.
fn pool_caps(
    get: &dyn Fn(&str) -> Result<String, String>,
) -> Result<runtime::pools::PoolCaps, String> {
    use runtime::pools::HOST_RUN_CEILING;
    let cap = |key: &str| -> Result<usize, String> { num::<usize>(key, &get(key)?) };
    let caps = runtime::pools::PoolCaps {
        store: cap("SPIRA_POOL_CAP_STORE")?,
        unit: cap("SPIRA_POOL_CAP_UNIT")?,
        git: cap("SPIRA_POOL_CAP_GIT")?,
        forge: cap("SPIRA_POOL_CAP_FORGE")?,
        host: cap("SPIRA_POOL_CAP_HOST")?,
        container: cap("SPIRA_POOL_CAP_CONTAINER")?,
        broker: cap("SPIRA_RUNTIME_BROKER_CAP")?,
    };
    if caps.container > HOST_RUN_CEILING {
        return Err(format!("SPIRA_POOL_CAP_CONTAINER is {}, over the host run ceiling of {HOST_RUN_CEILING} — refusing", caps.container));
    }
    Ok(caps)
}

fn num<T: std::str::FromStr + PartialOrd + Default>(key: &str, raw: &str) -> Result<T, String> {
    raw.trim()
        .parse::<T>()
        .ok()
        .filter(|v| *v > T::default())
        .ok_or_else(|| format!("{key} must be a positive integer, got {raw:?}"))
}

impl Settings {
    /// The keys the service reads for itself and for what its tasks share (the journal, the
    /// world, the forge). A task's own keys are on its row in `tasks::all()`.
    pub const SERVICE_KEYS: &'static [&'static str] = &[
        "SPIRA_LC_SOCKET",
        "SPIRA_VICTORIALOGS_URL",
        "SPIRA_LC_LIFECYCLE_ON_STORE",
        "SPIRA_RUN",
        "SPIRA_RUNTIME_STALL_LIMIT",
        "SPIRA_RUNTIME_SWEEP_SECS",
        "SPIRA_METRICS_ENDPOINT",
        "SPIRA_QUEUE_DIR",
        "SPIRA_REPO_MAP",
        "SPIRA_HOME_REPO",
        "SPIRA_MAIL",
        "SPIRA_ASK_LABEL",
        "SPIRA_WIKI",
        "SPIRA_SCOPE_LABEL",
        "SPIRA_FLOW_VELOCITY_FLOOR",
        "SPIRA_FLOW_DWELL_LIMIT_SECS",
        "SPIRA_ROUND_VM_STATE_DIR",
        "SPIRA_GH_API",
        "SPIRA_BROKER_GH_TOKEN",
        "SPIRA_BROKER_GH_CONFIG_DIR",
        "SPIRA_GH",
        crate::modes::KEY,
        "SPIRA_RUNTIME_SOCKET",
        "SPIRA_POOL_CAP_STORE",
        "SPIRA_POOL_CAP_UNIT",
        "SPIRA_POOL_CAP_GIT",
        "SPIRA_POOL_CAP_FORGE",
        "SPIRA_POOL_CAP_HOST",
        "SPIRA_POOL_CAP_CONTAINER",
        "SPIRA_RUNTIME_BROKER_CAP",
        runtime::units::UNITS_KEY,
    ];

    /// Every key `from_lookup` may read, each once: the service's, its real sources'
    /// (`sources::KEYS`, read by `sources::real`, not by `from_lookup`) and every task's. Each must be
    /// registered in spira/conf.d.
    pub fn keys() -> Vec<&'static str> {
        let mut out: Vec<&'static str> = vec![];
        for k in Self::SERVICE_KEYS
            .iter()
            .chain(crate::sources::KEYS)
            .chain(crate::tasks::all().flat_map(|t| t.keys.iter().flat_map(|ks| ks.iter())))
        {
            if !out.contains(k) {
                out.push(k);
            }
        }
        out
    }

    pub fn load() -> Result<Settings, String> {
        let mut settings = Self::from_lookup(&cfg)?
            .with_environment(&|k| std::env::var(k).ok().filter(|v| !v.is_empty()))?;
        settings.reconciler.home = spira_config::resolve::locate_home_for_process()?
            .to_string_lossy()
            .into_owned();
        Ok(settings)
    }

    /// The directories only the service's environment names.
    pub fn with_environment(
        mut self,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Settings, String> {
        let path = |k: &str| env(k).map(PathBuf::from);
        self.runtime_dir = path("XDG_RUNTIME_DIR").unwrap_or_default();
        self.world.cockpit_view_dir = path("XDG_RUNTIME_DIR")
            .map(|d| spira_config::cockpit_view_dir(&d))
            .unwrap_or_default();
        Ok(self)
    }

    /// Reads only the keys `keys()` names: one read of any other is refused, so a key cannot be
    /// read without `check-config` checking it.
    pub fn from_lookup(
        lookup: &dyn Fn(&str) -> Result<String, String>,
    ) -> Result<Settings, String> {
        let known = Self::keys();
        let get = |k: &str| {
            if known.contains(&k) {
                lookup(k)
            } else {
                Err(format!(
                    "{k} is read but neither the service nor any task declares it"
                ))
            }
        };
        let unresolved: Vec<&str> = known.iter().copied().filter(|k| get(k).is_err()).collect();
        if !unresolved.is_empty() {
            return Err(format!(
                "unregistered or unresolved config keys: {} — refusing",
                unresolved.join(", ")
            ));
        }
        let socket = get("SPIRA_LC_SOCKET")?;
        if socket.is_empty() {
            return Err("SPIRA_LC_SOCKET is empty — the journal has no door to the store".into());
        }
        let victorialogs_url = get("SPIRA_VICTORIALOGS_URL")?;
        if victorialogs_url.trim().is_empty() {
            return Err("SPIRA_VICTORIALOGS_URL is empty — every event is shipped there and there is no fallback".into());
        }
        let run_dir = PathBuf::from(get("SPIRA_RUN")?);
        let secs = |key: &str| -> Result<u64, String> { num(key, &get(key)?) };
        fn optional<T: std::str::FromStr>(
            get: &dyn Fn(&str) -> Result<String, String>,
            key: &str,
        ) -> Result<Option<T>, String> {
            let raw = get(key)?;
            match raw.trim() {
                "" => Ok(None),
                v => v
                    .parse::<T>()
                    .map(Some)
                    .map_err(|_| format!("{key} is not a valid value: {raw:?}")),
            }
        }
        let home_repo = get("SPIRA_HOME_REPO")?;
        if home_repo.is_empty() {
            return Err(
                "SPIRA_HOME_REPO is empty — no task can tell which repo is the home one".into(),
            );
        }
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
            every: num("SPIRA_CLAIM_PAGE_EVERY", &get("SPIRA_CLAIM_PAGE_EVERY")?)?,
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
        let control_socket = get("SPIRA_RUNTIME_SOCKET")?;
        if control_socket.trim().is_empty() {
            return Err(
                "SPIRA_RUNTIME_SOCKET is empty — scheduler status|halt|resume has no door".into(),
            );
        }
        let world = World {
            control_socket: PathBuf::from(&control_socket),
            proc_dir: PathBuf::from(system_paths::PROC),
            queue_dir: PathBuf::from(get("SPIRA_QUEUE_DIR")?),
            repo_map: PathBuf::from(get("SPIRA_REPO_MAP")?),
            home_repo,
            lc_socket: PathBuf::from(&socket),
            mail: PathBuf::from(get("SPIRA_MAIL")?),
            ask_label: get("SPIRA_ASK_LABEL")?,
            wiki: PathBuf::from(get("SPIRA_WIKI")?),
            overrides_dir: PathBuf::from(get("SPIRA_OVERRIDES")?),
            run_dir: run_dir.clone(),
            cr_tz: get("SPIRA_CR_TZ")?,
            cr_open_hour: get("SPIRA_CR_OPEN_HOUR")?,
            metrics_endpoint: Some(get("SPIRA_METRICS_ENDPOINT")?).filter(|e| !e.trim().is_empty()),
            scope_label: get("SPIRA_SCOPE_LABEL")?,
            velocity_floor: optional::<f64>(&get, "SPIRA_FLOW_VELOCITY_FLOOR")?,
            dwell_limit: optional::<u64>(&get, "SPIRA_FLOW_DWELL_LIMIT_SECS")?,
            export_bin: "tsd-lifecycle-export".into(),
            host_slot_dir: Some(get("SPIRA_ROUND_VM_STATE_DIR")?)
                .filter(|d| !d.trim().is_empty())
                .map(PathBuf::from),
            batches_on_store: match get("SPIRA_LC_LIFECYCLE_ON_STORE")?.trim() {
                "0" => false,
                "1" => true,
                _ => return Err("SPIRA_LC_LIFECYCLE_ON_STORE must be 0 or 1".into()),
            },
            ..World::default()
        };
        let units = get(runtime::units::UNITS_KEY)?;
        if units.trim().is_empty() {
            return Err(
                "SPIRA_UNITS is empty — it names the unit backend, and there is no fallback".into(),
            );
        }
        let task_config = crate::tasks::all()
            .flat_map(|t| t.keys.iter().flat_map(|ks| ks.iter()))
            .map(|k| Ok((k.to_string(), get(k)?)))
            .collect::<Result<_, String>>()?;
        let mut settings = Settings {
            task_config,
            pool_caps: pool_caps(&get)?,
            task_modes: crate::modes::parse(&get(crate::modes::KEY)?)?,
            control_socket: PathBuf::from(control_socket),
            units,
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
            world,
            heartbeat_url: get("SPIRA_RUNTIME_HEARTBEAT_URL")?,
            heartbeat_secs: num(
                "SPIRA_RUNTIME_HEARTBEAT_SECS",
                &get("SPIRA_RUNTIME_HEARTBEAT_SECS")?,
            )?,
            stall_limit: num(
                "SPIRA_RUNTIME_STALL_LIMIT",
                &get("SPIRA_RUNTIME_STALL_LIMIT")?,
            )?,
            sweep_secs: secs("SPIRA_RUNTIME_SWEEP_SECS")?,
            reconciler_backstop_secs: secs("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS")?,
            reconciler_table: reconciler_engine::table::EngineConfig::from_lookup(&get)?,
            reconciler_rows: crate::row_host::RowSource::default(),
            topics: Vec::new(),
            metrics_endpoint: Some(get("SPIRA_METRICS_ENDPOINT")?).filter(|e| !e.trim().is_empty()),
            run_dir,
            runtime_dir: PathBuf::new(),
            lc_socket: PathBuf::from(socket),
            victorialogs_url,
        };
        settings.topics = crate::tasks::declared_topics(&settings);
        crate::modes::apply(
            crate::tasks::all().map(|t| (t.build)(&settings)).collect(),
            &settings.task_modes,
        )?;
        Ok(settings)
    }

    /// A ping must finish well inside one beat.
    pub fn ping_deadline_ms(&self) -> u64 {
        (self.heartbeat_secs * 1000 / 2).clamp(500, 10_000)
    }

    pub fn marker_path(&self) -> Result<PathBuf, String> {
        if self.runtime_dir.as_os_str().is_empty() {
            return Err(
                "XDG_RUNTIME_DIR is unset — the in-flight marker has no tmpfs to live on; refusing"
                    .into(),
            );
        }
        Ok(runtime::marker::path_in(&self.runtime_dir))
    }

    pub fn otel_dir(&self) -> PathBuf {
        spira_otel::dir_of(&self.run_dir)
    }

    /// FNV-1a over the pinned values, so two records with one hash ran on one configuration.
    pub fn hash(&self) -> String {
        let text = format!("{}\n{}\n{}\n{:?}\n{}\n{}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{}\n{:?}\n{:?}\n{:?}\n{}\n{}\n{}", self.heartbeat_url, self.heartbeat_secs, self.stall_limit, self.metrics_endpoint, self.run_dir.display(), self.lc_socket.display(), self.deploy_verdict, self.forge, self.design_asks, self.brain_dirty, self.writer_grants, self.supersede_duty, self.bead_sweep, self.publish_backlog, self.overrides, self.readiness_dependents, self.reconciler, self.reconciler_flow, self.world, self.task_modes, self.control_socket.display(), self.pool_caps, self.cr_cadence, self.claim_count, self.sweep_secs, self.units, self.reconciler_backstop_secs);
        let h = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
        });
        format!("{h:016x}")
    }
}

#[cfg(any(test, feature = "integration"))]
pub use crate::fixture::fixture;

impl tasks_landing::Layout for Settings {
    fn queue_dir(&self) -> &std::path::Path {
        &self.world.queue_dir
    }
}
