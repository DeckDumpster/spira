//! The settings the host reads for itself: the journal's store, where events are shipped, the
//! control socket, the pools and the unit backend, and the values each row's `build` pins.
//! Read once at start; a running service keeps the values it started with until it is restarted.

use std::collections::BTreeMap;
use std::path::PathBuf;

use runtime::Mode;

#[derive(Clone, Debug, PartialEq)]
pub struct HostSettings {
    pub stall_limit: u32,
    /// Seconds between the engine's in-process sweeps for a store change nobody was told of.
    pub sweep_secs: u64,
    pub metrics_endpoint: Option<String>,
    pub run_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub lc_socket: PathBuf,
    /// Where every event is shipped; required, so a runtime that could not ship refuses to start.
    pub victorialogs_url: String,
    /// Every declared task with the mode it runs in.
    pub effective_modes: BTreeMap<String, Mode>,
    pub control_socket: PathBuf,
    /// The unit backend, as the config names it; `runtime::units::from_value` refuses an unknown one.
    pub units: String,
    /// Effects of each class running at once.
    pub pool_caps: runtime::pools::PoolCaps,
    /// The topic filters the rows declare, which the `topic.changed` source subscribes to.
    pub topics: Vec<String>,
    /// Every key a row declares, with the value read for it: what a row's `build` pins, so a task
    /// is built from the settings it is handed and never reaches for the process's config itself.
    pub task_config: BTreeMap<String, String>,
}

/// What the host reads of the settings it was composed with.
pub trait Pinned: task_kernel::Settings + Send + Sync + 'static {
    fn host(&self) -> &HostSettings;
    /// Names the configuration this process ran on: two records with one hash ran on one.
    fn hash(&self) -> String;
    /// The checks the engine runs for itself, which are no task.
    fn checks(&self) -> Vec<crate::composition::Check> {
        Vec::new()
    }
}

impl HostSettings {
    /// The keys the host reads for itself.
    pub const KEYS: &'static [&'static str] = &[
        "SPIRA_LC_SOCKET",
        "SPIRA_VICTORIALOGS_URL",
        "SPIRA_RUN",
        "SPIRA_RUNTIME_STALL_LIMIT",
        "SPIRA_RUNTIME_SWEEP_SECS",
        "SPIRA_METRICS_ENDPOINT",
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

    /// Reads the host's keys, and over `task_keys` the values the rows pin. `topics` is left for
    /// the composition, which knows what its rows declare.
    pub fn read(
        get: &dyn Fn(&str) -> Result<String, String>,
        declared: &[crate::modes::Declared],
        task_keys: impl Iterator<Item = &'static str>,
    ) -> Result<HostSettings, String> {
        let lc_socket = get("SPIRA_LC_SOCKET")?;
        if lc_socket.is_empty() {
            return Err("SPIRA_LC_SOCKET is empty — the journal has no door to the store".into());
        }
        let victorialogs_url = get("SPIRA_VICTORIALOGS_URL")?;
        if victorialogs_url.trim().is_empty() {
            return Err("SPIRA_VICTORIALOGS_URL is empty — every event is shipped there and there is no fallback".into());
        }
        let control_socket = get("SPIRA_RUNTIME_SOCKET")?;
        if control_socket.trim().is_empty() {
            return Err(
                "SPIRA_RUNTIME_SOCKET is empty — scheduler status|halt|resume has no door".into(),
            );
        }
        let units = get(runtime::units::UNITS_KEY)?;
        if units.trim().is_empty() {
            return Err(
                "SPIRA_UNITS is empty — it names the unit backend, and there is no fallback".into(),
            );
        }
        let task_config = task_keys
            .map(|k| Ok((k.to_string(), get(k)?)))
            .collect::<Result<_, String>>()?;
        Ok(HostSettings {
            stall_limit: positive(
                "SPIRA_RUNTIME_STALL_LIMIT",
                &get("SPIRA_RUNTIME_STALL_LIMIT")?,
            )?,
            sweep_secs: positive(
                "SPIRA_RUNTIME_SWEEP_SECS",
                &get("SPIRA_RUNTIME_SWEEP_SECS")?,
            )?,
            metrics_endpoint: Some(get("SPIRA_METRICS_ENDPOINT")?).filter(|e| !e.trim().is_empty()),
            run_dir: PathBuf::from(get("SPIRA_RUN")?),
            runtime_dir: PathBuf::new(),
            lc_socket: PathBuf::from(lc_socket),
            victorialogs_url,
            effective_modes: crate::modes::effective(
                declared,
                &crate::modes::parse(&get(crate::modes::KEY)?)?,
            )?,
            control_socket: PathBuf::from(control_socket),
            units,
            pool_caps: pool_caps(get)?,
            topics: Vec::new(),
            task_config,
        })
    }

    /// The directory only the service's environment names.
    pub fn with_runtime_dir(mut self, dir: Option<PathBuf>) -> HostSettings {
        self.runtime_dir = dir.unwrap_or_default();
        self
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
}

/// Every class's cap, each a positive integer; a container cap over the host run ceiling refuses
/// rather than being clamped, so the configured number is the one in force.
fn pool_caps(
    get: &dyn Fn(&str) -> Result<String, String>,
) -> Result<runtime::pools::PoolCaps, String> {
    use runtime::pools::HOST_RUN_CEILING;
    let cap = |key: &str| -> Result<usize, String> { positive::<usize>(key, &get(key)?) };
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

/// `raw` as a positive number, or the refusal naming `key`.
pub fn positive<T: std::str::FromStr + PartialOrd + Default>(
    key: &str,
    raw: &str,
) -> Result<T, String> {
    raw.trim()
        .parse::<T>()
        .ok()
        .filter(|v| *v > T::default())
        .ok_or_else(|| format!("{key} must be a positive integer, got {raw:?}"))
}
