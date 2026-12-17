//! Where things are: the releases directory, the run directory, how many releases to keep,
//! the systemd unit directory, and the host values units are rendered with.
//!
//! Resolved from flags, then THE ONE SOURCE OF CONFIG: the file `$SPIRA_TOML` names, read
//! through `spira_config::process::cfg`/`cfg_parse` (per Ryan 2026-10-05). No registered key
//! here carries an environment override or a literal default of its own any more — a key
//! `cfg` cannot resolve is a refusal naming it, never a guessed value. [`unit_dir_from_env`]
//! and [`Config::hotfix_alert_hours`] are the two exceptions: `SPIRA_UNIT_DIR` and
//! `SPIRA_HOTFIX_ALERT_HOURS` are not registered keys (no `spira/conf.d/` entry), so they
//! keep reading the raw environment exactly as before.

use spira_config::SpiraToml;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The environment a `Config` is resolved from — a map, so tests pass their own. Only ever
/// consulted for keys that are NOT registered config (`SPIRA_UNIT_DIR`, `HOME`,
/// `XDG_CONFIG_HOME`, `SPIRA_HOTFIX_ALERT_HOURS`, `DOLT`, `SPIRA_INSTALL_LC_STORE_CONSIDERED`) — every registered key comes from
/// [`Registered`] instead.
pub type Env = BTreeMap<String, String>;

pub fn process_env() -> Env {
    std::env::vars().collect()
}

#[derive(Debug, Clone, Default)]
pub struct Flags {
    pub releases: Option<PathBuf>,
    pub run: Option<PathBuf>,
    pub keep: Option<usize>,
}

/// [`Config::resolve`] against the registry of the release at `rel`, for a verb acting on it.
pub fn resolve_as_release(flags: &Flags, env: &Env, rel: &Path) -> Result<Config, String> {
    let home = rel.join("spira");
    let registry = home.join("conf.d");
    if !registry.is_dir() {
        return Err(format!("{} is not a directory — refusing to judge this release against another release's registry", registry.display()));
    }
    // Left set: `cfg` re-reads the home on every call, so later reads must judge the same registry.
    spira_config::resolve::set_home_for_process(&home);
    Config::resolve(flags, env)
}

/// Every registered config key [`Config::resolve`] reads through `cfg`/`cfg_parse`, already
/// resolved to a `String` — what [`Config::resolve_with`] (the pure half of resolution) takes
/// instead of touching `spira_config` itself. Tests build this directly (per Ryan 2026-10-05:
/// one source of config; pure logic takes config as arguments, never the per-process cache).
/// An empty field is exactly what `cfg` returns for a key the config file declares empty on
/// purpose (`SPIRA_DB`, `SPIRA_ALERT_GLOB`'s own siblings) — not a missing value.
#[derive(Debug, Clone, Default)]
pub struct Registered {
    pub releases: String,
    pub run: String,
    pub releases_keep: String,
    pub instance: String,
    pub home_repo: String,
    pub path: String,
    pub db: String,
    pub dolt_data: String,
    pub dolt_mem_limit_mib: String,
    pub dolt_mem_max_mib: String,
    pub snap_stale_s: String,
    pub watchtower_start_timeout_s: String,
    pub sccache_dav_addr: String,
    pub sccache_dav_root: String,
    pub test_docker_socket: String,
    pub container_backend: String,
    pub lc_password_file: String,
    pub lc_store_path: String,
    pub repo_map: String,
    pub broker_socket: String,
    pub deploy_adapter: String,
    /// Why `deploy_adapter` could not be read, when it could not.
    pub deploy_adapter_refusal: String,
    pub deploy_ready_secs: String,
    /// Why `deploy_ready_secs` could not be read, when it could not.
    pub deploy_ready_secs_refusal: String,
    pub local_units: String,
    /// Why `local_units` could not be read, when it could not.
    pub local_units_refusal: String,
    /// Why `broker_socket` could not be read, when it could not.
    pub broker_socket_refusal: String,
    pub tailscale: String,
    /// Why `tailscale` could not be read, when it could not.
    pub tailscale_refusal: String,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub releases: PathBuf,
    pub run: Option<PathBuf>,
    pub keep: usize,
    pub unit_dir: PathBuf,
    /// Non-registered ambient reads only: `DOLT`, `PATH` ([`Config::which`]) and
    /// `SPIRA_HOTFIX_ALERT_HOURS` ([`Config::hotfix_alert_hours`]) — never a registered key.
    env: Env,
    instance: String,
    home_repo: Option<String>,
    path_raw: String,
    db: String,
    dolt_data: String,
    dolt_mem_limit_mib: String,
    dolt_mem_max_mib: String,
    snap_stale_s: String,
    watchtower_start_timeout_s: String,
    sccache_dav_addr: String,
    sccache_dav_root: String,
    test_docker_socket: String,
    container_backend: String,
    lc_password_file: String,
    lc_store_path: String,
    repo_map: String,
    broker_socket: String,
    pub broker_socket_refusal: String,
    tailscale: String,
    tailscale_refusal: String,
    /// `SPIRA_DEPLOY_ADAPTER`: the adapter that names a release's unit files; empty is the built-in renderer.
    pub deploy_adapter: String,
    /// Why `deploy_adapter` could not be read, when it could not: an activation then refuses.
    pub deploy_adapter_refusal: String,
    /// `SPIRA_DEPLOY_READY_SECS` as read, and why it could not be: an activation under an adapter then refuses.
    pub deploy_ready_secs: String,
    pub deploy_ready_secs_refusal: String,
    pub local_units: String,
    /// Why `local_units` could not be read, when it could not.
    pub local_units_refusal: String,
    /// `spira.hotfix_alert_hours` from the host config document — `SPIRA_HOTFIX_ALERT_HOURS`
    /// is not a registered key, so this one field is still read from the typed document
    /// rather than `cfg_parse` (see [`Config::hotfix_alert_hours`]).
    hotfix_alert_hours_toml: Option<u32>,
    /// Whether spira-lc runs as a system service here (`spira_config::resolve::lc_system_mode`):
    /// a fact about the host, so only [`Config::resolve`] looks.
    pub lc_system_mode: bool,
}

/// Default hours a standing hotfix may run before `release status` alerts (DESIGN.md
/// "Hotfix: visibility") — `SPIRA_HOTFIX_ALERT_HOURS` is not a registered key, so this
/// crate-local default stands (nothing in `spira_config`'s registry owns it).
pub const DEFAULT_HOTFIX_ALERT_HOURS: u64 = 4;

fn nonempty(v: &str) -> Option<String> {
    (!v.is_empty()).then(|| v.to_string())
}

fn nonempty_opt(v: Option<&String>) -> Option<String> {
    v.filter(|s| !s.is_empty()).cloned()
}

/// The systemd user unit directory: `SPIRA_UNIT_DIR`, else `$XDG_CONFIG_HOME/systemd/user`,
/// else `$HOME/.config/systemd/user`. `SPIRA_UNIT_DIR` is not a registered config key (no
/// `spira/conf.d/` entry) — ambient environment, same as always. A standalone function (not
/// only a [`Config`] field) so a caller that needs only this — `release intake`, which has
/// nothing to do with `spira-releases/` at all — is never coupled to [`Config::resolve`]'s own
/// requirement that the releases directory resolve too (DESIGN.md "intake": intake's own
/// config is orthogonal to a release's).
pub fn unit_dir_from_env(env: &Env) -> Result<PathBuf, String> {
    nonempty_opt(env.get("SPIRA_UNIT_DIR"))
        .map(PathBuf::from)
        .or_else(|| {
            nonempty_opt(env.get("XDG_CONFIG_HOME")).map(|x| PathBuf::from(x).join("systemd/user"))
        })
        .or_else(|| {
            nonempty_opt(env.get("HOME")).map(|h| PathBuf::from(h).join(".config/systemd/user"))
        })
        .ok_or_else(|| {
            "no systemd unit directory: set SPIRA_UNIT_DIR, XDG_CONFIG_HOME or HOME".to_string()
        })
}

impl Config {
    /// Resolve from `flags`, `env` (non-registered ambient reads only) and the one source of
    /// config: every registered key this crate needs, through `spira_config::process::cfg`/
    /// `cfg_parse`. `Err` on the first key that cannot resolve, naming it — never a default.
    pub fn resolve(flags: &Flags, env: &Env) -> Result<Config, String> {
        use spira_config::process::cfg;
        let doc = spira_config::discover(None)
            .map(|p| spira_config::load(&p))
            .transpose()?;
        let broker_socket = cfg(spira_config::broker::SOCKET_KEY);
        // An active registry older than the key refuses it; only a switch needs the answer.
        let deploy_adapter = cfg(crate::deploy::KEY);
        let deploy_ready_secs = cfg(crate::deploy::READY_KEY);
        let local_units = cfg("SPIRA_LOCAL_UNITS");
        let tailscale = cfg("SPIRA_TAILSCALE");
        let reg = Registered {
            tailscale_refusal: tailscale.as_ref().err().cloned().unwrap_or_default(),
            tailscale: tailscale.unwrap_or_default(),
            releases: cfg("SPIRA_RELEASES")?,
            run: cfg("SPIRA_RUN")?,
            releases_keep: cfg("SPIRA_RELEASES_KEEP")?,
            instance: cfg("SPIRA_INSTANCE")?,
            home_repo: cfg("SPIRA_HOME_REPO")?,
            path: cfg("SPIRA_PATH")?,
            db: cfg("SPIRA_DB")?,
            dolt_data: cfg("SPIRA_DOLT_DATA")?,
            // Unregistered in an older active registry, as below: empty refuses the render.
            dolt_mem_limit_mib: cfg("SPIRA_DOLT_MEM_LIMIT_MIB").unwrap_or_default(),
            dolt_mem_max_mib: cfg("SPIRA_DOLT_MEM_MAX_MIB").unwrap_or_default(),
            snap_stale_s: cfg("SPIRA_SNAP_STALE_S")?,
            watchtower_start_timeout_s: cfg("SPIRA_WATCHTOWER_START_TIMEOUT_S")?,
            sccache_dav_addr: cfg("SPIRA_SCCACHE_DAV_ADDR")?,
            // `release build` resolves against the ACTIVE release's registry, which does not
            // register this key until the release that adds it is the active one:
            // unregistered there is unset, and unset means the run directory's store.
            sccache_dav_root: cfg("SPIRA_SCCACHE_DAV_ROOT").unwrap_or_default(),
            test_docker_socket: cfg("SPIRA_TEST_DOCKER_SOCKET").unwrap_or_default(),
            container_backend: cfg(spira_config::container_backend::BACKEND_KEY)?,
            lc_password_file: cfg("SPIRA_LC_PASSWORD_FILE")?,
            lc_store_path: cfg("SPIRA_LC_STORE_PATH")?,
            repo_map: cfg("SPIRA_REPO_MAP")?,
            deploy_adapter_refusal: deploy_adapter.as_ref().err().cloned().unwrap_or_default(),
            deploy_adapter: deploy_adapter.unwrap_or_default(),
            deploy_ready_secs_refusal: deploy_ready_secs
                .as_ref()
                .err()
                .cloned()
                .unwrap_or_default(),
            deploy_ready_secs: deploy_ready_secs.unwrap_or_default(),
            local_units_refusal: local_units.as_ref().err().cloned().unwrap_or_default(),
            local_units: local_units.unwrap_or_default(),
            // An active registry older than the key refuses it. That must not refuse every
            // release command: only placing the broker's config needs it, and says why.
            broker_socket_refusal: broker_socket.as_ref().err().cloned().unwrap_or_default(),
            broker_socket: broker_socket.unwrap_or_default(),
        };
        let cfg = Config::resolve_with(flags, env, doc, &reg)?;
        Ok(Config {
            lc_system_mode: spira_config::resolve::lc_system_mode(),
            ..cfg
        })
    }

    /// The pure half of resolution: `flags` override `reg` (every registered key, already
    /// resolved by the caller — see [`Config::resolve`]); `env` is consulted only for the
    /// handful of non-registered ambient keys; `doc` only for `spira.hotfix_alert_hours`
    /// (also not registered). No `spira_config::process` call happens in here, so a test can
    /// drive every path by constructing `Registered`/`Env`/`doc` directly, independent of the
    /// per-process config cache.
    pub fn resolve_with(
        flags: &Flags,
        env: &Env,
        doc: Option<SpiraToml>,
        reg: &Registered,
    ) -> Result<Config, String> {
        let releases = flags
            .releases
            .clone()
            .or_else(|| nonempty(&reg.releases).map(PathBuf::from))
            .ok_or("no releases directory: pass --releases, or set spira.releases (SPIRA_RELEASES) in the config file")?;
        let run = flags
            .run
            .clone()
            .or_else(|| nonempty(&reg.run).map(PathBuf::from));
        let keep = match flags.keep {
            Some(k) => k,
            None => reg
                .releases_keep
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|k| *k >= 1)
                .ok_or_else(|| {
                    format!(
                        "SPIRA_RELEASES_KEEP must be a whole number >= 1, got {:?}",
                        reg.releases_keep
                    )
                })?,
        };
        let unit_dir = unit_dir_from_env(env)?;
        let hotfix_alert_hours_toml = doc
            .and_then(|t| t.spira)
            .and_then(|s| spira_config::said(s.get_u32("SPIRA_HOTFIX_ALERT_HOURS")));
        Ok(Config {
            releases,
            run,
            keep,
            unit_dir,
            env: env.clone(),
            instance: reg.instance.clone(),
            home_repo: nonempty(&reg.home_repo),
            path_raw: reg.path.clone(),
            db: reg.db.clone(),
            dolt_data: reg.dolt_data.clone(),
            dolt_mem_limit_mib: reg.dolt_mem_limit_mib.clone(),
            dolt_mem_max_mib: reg.dolt_mem_max_mib.clone(),
            snap_stale_s: reg.snap_stale_s.clone(),
            watchtower_start_timeout_s: reg.watchtower_start_timeout_s.clone(),
            sccache_dav_addr: reg.sccache_dav_addr.clone(),
            sccache_dav_root: reg.sccache_dav_root.clone(),
            test_docker_socket: reg.test_docker_socket.clone(),
            container_backend: reg.container_backend.clone(),
            lc_password_file: reg.lc_password_file.clone(),
            lc_store_path: reg.lc_store_path.clone(),
            repo_map: reg.repo_map.clone(),
            broker_socket: reg.broker_socket.clone(),
            broker_socket_refusal: reg.broker_socket_refusal.clone(),
            tailscale: reg.tailscale.clone(),
            tailscale_refusal: reg.tailscale_refusal.clone(),
            deploy_adapter: reg.deploy_adapter.clone(),
            deploy_adapter_refusal: reg.deploy_adapter_refusal.clone(),
            deploy_ready_secs: reg.deploy_ready_secs.clone(),
            deploy_ready_secs_refusal: reg.deploy_ready_secs_refusal.clone(),
            local_units: reg.local_units.clone(),
            local_units_refusal: reg.local_units_refusal.clone(),
            hotfix_alert_hours_toml,
            lc_system_mode: false,
        })
    }

    /// The `SPIRA_TOML` spec (one file, or `base:override` layers) the running system reads.
    pub fn toml_spec(&self) -> Option<String> {
        self.env("SPIRA_TOML")
    }

    /// Whether `SPIRA_INSTALL_LC_STORE_CONSIDERED` says this run leaves the lifecycle store alone.
    pub fn lc_store_considered(&self) -> bool {
        self.env("SPIRA_INSTALL_LC_STORE_CONSIDERED").is_some()
    }

    /// `$SPIRA_RUN/release`, where the history and the hotfix record live.
    pub fn state_dir(&self) -> Result<PathBuf, String> {
        self.run
            .as_deref()
            .map(crate::deploy::state_dir)
            .ok_or_else(|| {
                "no run directory: pass --run, or set spira.run (SPIRA_RUN) in the config file"
                    .to_string()
            })
    }

    /// A non-registered ambient key (`DOLT`, `PATH` via [`Config::which`],
    /// `SPIRA_INSTALL_LC_STORE_CONSIDERED` or `SPIRA_HOTFIX_ALERT_HOURS`) — never a registered config key, which always comes
    /// through a [`Config`] field resolved at construction instead.
    fn env(&self, key: &str) -> Option<String> {
        nonempty_opt(self.env.get(key))
    }

    /// `spira.tailscale`: which env a build links. Refused by name when unset or unreadable.
    pub fn tailscale(&self) -> Result<bool, String> {
        if !self.tailscale_refusal.is_empty() {
            return Err(self.tailscale_refusal.clone());
        }
        spira_config::funnel::tailscale_on(&self.tailscale)
    }

    pub fn home(&self) -> Result<PathBuf, String> {
        self.env("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is unset".to_string())
    }

    /// The instance suffix of per-instance unit names (`SPIRA_INSTANCE`).
    pub fn instance(&self) -> String {
        self.instance.clone()
    }

    pub fn home_repo(&self) -> Option<String> {
        self.home_repo.clone()
    }

    /// The box's own tool-directory tail (`SPIRA_PATH`) — the same value
    /// [`host_values`](Config::host_values) renders into `SPIRA_PATH_TAIL`, and what a child
    /// process this crate spawns *from* a release (verify's pre-activate, sp-vrn3v) appends
    /// to [`spira_config::release_path_with_env_and_tail`] after that release's own directories.
    /// `Err`, naming the offending entry, when a segment resolves inside a release or a
    /// checkout (sp-c7b85).
    pub fn path_tail(&self) -> Result<String, String> {
        let refusals = spira_config::tail_refusals(&self.path_raw);
        if !refusals.is_empty() {
            return Err(refusals.join("; "));
        }
        Ok(self.path_raw.clone())
    }

    /// The host values unit templates are rendered with (DESIGN.md "Render"): every
    /// registered key as `spira_config::process::cfg` already resolved it, plus `DOLT`
    /// (not registered — the ambient environment, else a `PATH` lookup). A key with no
    /// value maps to the empty string, which the renderer refuses when a template uses it.
    ///
    /// `Err` only for `SPIRA_PATH_TAIL` (sp-c7b85): see [`Config::path_tail`].
    pub fn host_values(&self) -> Result<BTreeMap<String, String>, String> {
        let mut m = BTreeMap::new();
        m.insert(
            "SPIRA_RUN".into(),
            self.run
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        );
        m.insert("SPIRA_DB".into(), self.db.clone());
        m.insert("SPIRA_INSTANCE".into(), self.instance());
        m.insert("SPIRA_DOLT_DATA".into(), self.dolt_data.clone());
        m.insert(
            "SPIRA_DOLT_MEM_LIMIT_MIB".into(),
            self.dolt_mem_limit_mib.clone(),
        );
        m.insert(
            "SPIRA_DOLT_MEM_MAX_MIB".into(),
            self.dolt_mem_max_mib.clone(),
        );
        m.insert("SPIRA_SNAP_STALE_S".into(), self.snap_stale_s.clone());
        m.insert(
            "SPIRA_WATCHTOWER_START_TIMEOUT_S".into(),
            self.watchtower_start_timeout_s.clone(),
        );
        // DOLT is not a registered config key (spira/conf.d) — ambient env, else a PATH lookup.
        let env_bin = self
            .env("HOME")
            .map(|h| spira_config::spira_env_bin(&h))
            .unwrap_or_default();
        let env_dolt = PathBuf::from(&env_bin).join("dolt");
        m.insert("SPIRA_ENV_PATH".into(), env_bin);
        m.insert(
            "DOLT".into(),
            self.env("DOLT")
                .or_else(|| {
                    crate::fsutil::is_executable(&env_dolt).then(|| env_dolt.display().to_string())
                })
                .or_else(|| self.which("dolt"))
                .unwrap_or_default(),
        );
        m.insert(
            crate::units::SCCACHE_DAV_ADDR_KEY.into(),
            self.sccache_dav_addr.clone(),
        );
        // Empty means the run directory's store, as `install` resolves it (bootstrap.rs).
        let run = self
            .run
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let dav_root = if self.sccache_dav_root.is_empty() && !run.is_empty() {
            format!("{run}/sccache-dav")
        } else {
            self.sccache_dav_root.clone()
        };
        m.insert("SPIRA_SCCACHE_DAV_ROOT".into(), dav_root);
        // Unset run or a refused path leaves both empty, which refuses a template using them.
        let test_socket = Some(&run)
            .filter(|r| !r.is_empty())
            .and_then(|r| {
                spira_config::container_backend::test_docker_socket(&self.test_docker_socket, r)
                    .ok()
            })
            .unwrap_or_default();
        let test_dir = test_socket.rsplit_once('/').map_or("", |(d, _)| d);
        m.insert(
            spira_config::container_backend::BACKEND_KEY.into(),
            self.container_backend.clone(),
        );
        m.insert("TEST_DOCKER_DIR".into(), test_dir.to_string());
        m.insert("SPIRA_TEST_DOCKER_SOCKET".into(), test_socket);
        let socket = spira_config::broker::socket_path(&run, &|_| Ok(self.broker_socket.clone()));
        m.insert(
            spira_config::broker::SOCKET_KEY.into(),
            socket.unwrap_or_default(),
        );
        m.insert(
            "SPIRA_LC_PASSWORD_FILE".into(),
            self.lc_password_file.clone(),
        );
        m.insert("SPIRA_LC_STORE_PATH".into(), self.lc_store_path.clone());
        // The spec every unit runs under (the one source); empty refuses any template using it.
        m.insert(
            "SPIRA_TOML".into(),
            self.env("SPIRA_TOML").unwrap_or_default(),
        );
        m.insert("SPIRA_REPO_MAP".into(), self.repo_map.clone());
        let tail = self.path_tail()?;
        m.insert(
            "SPIRA_PATH_TAIL".into(),
            if tail.is_empty() {
                String::new()
            } else {
                format!(":{tail}")
            },
        );
        Ok(m)
    }

    /// Hours a standing hotfix may run before `release status` emits its ALERT line
    /// (DESIGN.md "Hotfix: visibility"): `SPIRA_HOTFIX_ALERT_HOURS`, else
    /// `spira.hotfix_alert_hours`, else [`DEFAULT_HOTFIX_ALERT_HOURS`]. Neither key is
    /// registered (no `spira/conf.d/` entry), so this is the one place in this crate that
    /// still reads the raw environment/document rather than `cfg`/`cfg_parse`. `Err` on a
    /// non-numeric or zero override, naming it, rather than silently alerting on every pass
    /// or never at all.
    pub fn hotfix_alert_hours(&self) -> Result<u64, String> {
        if let Some(s) = self.env("SPIRA_HOTFIX_ALERT_HOURS") {
            return s
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|h| *h >= 1)
                .ok_or_else(|| {
                    format!("SPIRA_HOTFIX_ALERT_HOURS must be a whole number >= 1, got {s:?}")
                });
        }
        match self.hotfix_alert_hours_toml {
            None => Ok(DEFAULT_HOTFIX_ALERT_HOURS),
            Some(0) => Err("spira.hotfix_alert_hours must be >= 1, got 0".to_string()),
            Some(h) => Ok(u64::from(h)),
        }
    }

    /// `DOLT` is not a registered config key — a `PATH` lookup, then the install locations
    /// a scrubbed `PATH` omits, so activation renders the same unit from any caller.
    fn which(&self, prog: &str) -> Option<String> {
        let mut dirs: Vec<PathBuf> = self
            .env("PATH")
            .map(|p| {
                p.split(':')
                    .filter(|d| !d.is_empty())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(h) = self.env("HOME") {
            dirs.push(PathBuf::from(&h).join(".local/bin"));
            dirs.push(PathBuf::from(&h).join("go/bin"));
        }
        dirs.extend(
            [
                system_paths::USR_LOCAL_BIN,
                system_paths::USR_BIN,
                system_paths::BIN,
            ]
            .map(PathBuf::from),
        );
        dirs.iter()
            .map(|d| d.join(prog))
            .find(|p| crate::fsutil::is_executable(p))
            .map(|p| p.display().to_string())
    }
}
