//! The service's settings: the host's own (`runtime_host::HostSettings`) and each group's
//! config, read once at start from the keys the host and the rows declare.

use std::path::PathBuf;

use runtime_host::HostSettings;
use runtime_watchers::config::WatcherConfigs;
use runtime_watchers::row_host::RowSource;
use spira_config::process::cfg;
use task_kernel::world::World;

use crate::groups::COMPOSITION;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub host: HostSettings,
    pub heartbeat_url: String,
    pub heartbeat_secs: u64,
    /// How long a reconciler row may go without a pass of any cause before it looks anyway.
    pub reconciler_backstop_secs: u64,
    /// The row engine's step budget, handoff limit, grace and backstop, from its four keys.
    pub reconciler_table: reconciler_engine::table::EngineConfig,
    /// The rows the engine runs; none is registered by the service itself.
    pub reconciler_rows: RowSource,
    pub watchers: WatcherConfigs,
    pub world: World,
}

impl task_kernel::Settings for Settings {
    fn task_config(&self) -> &std::collections::BTreeMap<String, String> {
        &self.host.task_config
    }

    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn queue_dir(&self) -> &std::path::Path {
        &self.world.queue_dir
    }

    fn repo_map(&self) -> &std::path::Path {
        &self.world.repo_map
    }

    fn wiki(&self) -> &std::path::Path {
        &self.world.wiki
    }

    fn observing(&self, task: &str) -> bool {
        self.host.effective_modes.get(task) == Some(&runtime::Mode::Observe)
    }
}

impl runtime_host::Pinned for Settings {
    fn host(&self) -> &HostSettings {
        &self.host
    }

    fn checks(&self) -> Vec<runtime_host::Check> {
        runtime_watchers::checks::registrations(&runtime_watchers::checks::CheckConfig {
            heartbeat_secs: self.heartbeat_secs,
            ping_deadline_ms: self.ping_deadline_ms(),
            sweep_secs: self.host.sweep_secs,
            run_dir: self.world.run_dir.clone(),
        })
        .into_iter()
        .map(|(reg, boot)| runtime_host::Check { reg, boot })
        .collect()
    }

    /// FNV-1a over the pinned values, so two records with one hash ran on one configuration.
    fn hash(&self) -> String {
        let (h, w) = (&self.host, &self.watchers);
        let text = format!(
            "{}\n{}\n{}\n{:?}\n{}\n{}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{}\n{:?}\n{}\n{}\n{}",
            self.heartbeat_url,
            self.heartbeat_secs,
            h.stall_limit,
            h.metrics_endpoint,
            h.run_dir.display(),
            h.lc_socket.display(),
            w.forge,
            w.reconciler,
            w.tasks,
            self.world,
            h.effective_modes,
            h.control_socket.display(),
            h.pool_caps,
            h.sweep_secs,
            h.units,
            self.reconciler_backstop_secs
        );
        let h = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
        });
        format!("{h:016x}")
    }
}

fn positive<T: std::str::FromStr + PartialOrd + Default>(
    key: &str,
    raw: &str,
) -> Result<T, String> {
    runtime_host::settings::positive(key, raw)
}

impl Settings {
    /// The keys the service reads for what its tasks share (the world, the forge); the host's own
    /// are `HostSettings::KEYS`, and a task's own are on its row in `groups::all()`.
    pub const SERVICE_KEYS: &'static [&'static str] = &[
        "SPIRA_RUNTIME_HEARTBEAT_URL",
        "SPIRA_RUNTIME_HEARTBEAT_SECS",
        "SPIRA_LC_LIFECYCLE_ON_STORE",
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
    ];

    /// Every key `from_lookup` may read, each once: the host's, the service's, the real sources'
    /// (`sources::KEYS`, read by `sources::real`, not by `from_lookup`) and every task's. Each must be
    /// registered in spira/conf.d.
    pub fn keys() -> Vec<&'static str> {
        let mut out: Vec<&'static str> = vec![];
        for k in HostSettings::KEYS
            .iter()
            .chain(Self::SERVICE_KEYS)
            .chain(runtime_host::sources::KEYS)
            .chain(
                COMPOSITION
                    .all()
                    .flat_map(|t| t.keys.iter().flat_map(|ks| ks.iter())),
            )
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
        settings.watchers.reconciler.home = spira_config::resolve::locate_home_for_process()?
            .to_string_lossy()
            .into_owned();
        Ok(settings)
    }

    /// The directories only the service's environment names.
    pub fn with_environment(
        mut self,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Settings, String> {
        let dir = env("XDG_RUNTIME_DIR").map(PathBuf::from);
        self.world.cockpit_view_dir = dir
            .as_deref()
            .map(spira_config::cockpit_view_dir)
            .unwrap_or_default();
        self.host = self.host.with_runtime_dir(dir);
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
        let host = HostSettings::read(
            &get,
            COMPOSITION.declared,
            COMPOSITION
                .all()
                .flat_map(|t| t.keys.iter().flat_map(|ks| ks.iter()))
                .copied(),
        )?;
        let home_repo = get("SPIRA_HOME_REPO")?;
        if home_repo.is_empty() {
            return Err(
                "SPIRA_HOME_REPO is empty — no task can tell which repo is the home one".into(),
            );
        }
        let watchers = WatcherConfigs::read(&get, &home_repo, &host.run_dir)?;
        let world = World {
            control_socket: host.control_socket.clone(),
            proc_dir: PathBuf::from(system_paths::PROC),
            queue_dir: PathBuf::from(get("SPIRA_QUEUE_DIR")?),
            repo_map: PathBuf::from(get("SPIRA_REPO_MAP")?),
            home_repo,
            lc_socket: host.lc_socket.clone(),
            mail: PathBuf::from(get("SPIRA_MAIL")?),
            ask_label: get("SPIRA_ASK_LABEL")?,
            wiki: PathBuf::from(get("SPIRA_WIKI")?),
            overrides_dir: PathBuf::from(get("SPIRA_OVERRIDES")?),
            run_dir: host.run_dir.clone(),
            cr_tz: get("SPIRA_CR_TZ")?,
            cr_open_hour: get("SPIRA_CR_OPEN_HOUR")?,
            metrics_endpoint: host.metrics_endpoint.clone(),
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
        let mut settings = Settings {
            host,
            watchers,
            world,
            heartbeat_url: get("SPIRA_RUNTIME_HEARTBEAT_URL")?,
            heartbeat_secs: positive(
                "SPIRA_RUNTIME_HEARTBEAT_SECS",
                &get("SPIRA_RUNTIME_HEARTBEAT_SECS")?,
            )?,
            reconciler_backstop_secs: positive(
                "SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS",
                &get("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS")?,
            )?,
            reconciler_table: reconciler_engine::table::EngineConfig::from_lookup(&get)?,
            reconciler_rows: RowSource::default(),
        };
        settings.host.topics = COMPOSITION.declared_topics(&settings);
        runtime_host::modes::apply(
            COMPOSITION.all().map(|t| (t.build)(&settings)).collect(),
            &settings.host.effective_modes,
        )?;
        Ok(settings)
    }

    /// A ping must finish well inside one beat.
    pub fn ping_deadline_ms(&self) -> u64 {
        (self.heartbeat_secs * 1000 / 2).clamp(500, 10_000)
    }
}
