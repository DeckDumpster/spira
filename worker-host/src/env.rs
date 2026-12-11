use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::sentinel_call::{Calling, ProcessCalling};
use runtime::ports::Proc;
use runtime::units::Units;

/// Runs the work request `id` to its bound: its exit code and what it printed.
pub type Exec = Box<dyn Fn(&str, u64) -> (i32, String) + Send + Sync>;

/// Everything a runner reaches outside itself through, so a test hands it fakes.
pub struct Env {
    pub run_dir: PathBuf,
    pub lc_socket: PathBuf,
    pub overrides_dir: PathBuf,
    pub units: Option<Arc<dyn Units>>,
    pub proc: Arc<dyn Proc>,
    pub calling: Box<dyn Calling + Send + Sync>,
    pub exec: Exec,
    /// What the last successful overrides pass read; a pass with nothing changed starts nothing.
    pub overrides_held: crate::overrides::Held,
    pub wiki: PathBuf,
    pub mail: PathBuf,
    pub ask_label: String,
    pub metrics_endpoint: Option<String>,
    /// Where the samplers read the cgroup counters, the process table and the disks.
    pub usage_roots: runtime::usage::Roots,
    /// The unit counters the previous `watch.unit_usage.sample` saw, and the totals so far.
    pub unit_usage: Mutex<crate::unit_usage::Tracker>,
    /// The filing hosts' outboxes, over ssh, and the store's beads.
    pub filings: Box<dyn filings_collect::World + Send + Sync>,
    pub repo_map: PathBuf,
    pub home_repo: String,
    /// How the program reaches the broker, to say a stop it lifted.
    pub dial: runtime_host::dial::Dial,
}

impl Env {
    /// The environment of the process: its pinned config's run directory, store socket and
    /// overrides, and the unit manager the scheduler would have used.
    pub fn pinned(units: Option<Arc<dyn Units>>) -> Result<Env, String> {
        let run_dir = PathBuf::from(spira_config::process::cfg("SPIRA_RUN")?);
        let lc_socket = PathBuf::from(spira_config::process::cfg("SPIRA_LC_SOCKET")?);
        Ok(Env {
            filings: Box::new(filings_collect::real::Real::over(
                spira_store::lc_call::LcClient::socket(&lc_socket),
            )),
            lc_socket: lc_socket.clone(),
            repo_map: PathBuf::from(spira_config::process::cfg("SPIRA_REPO_MAP")?),
            home_repo: spira_config::process::cfg("SPIRA_HOME_REPO")?,
            wiki: PathBuf::from(spira_config::process::cfg("SPIRA_WIKI")?),
            mail: PathBuf::from(spira_config::process::cfg("SPIRA_MAIL")?),
            ask_label: spira_config::process::cfg("SPIRA_ASK_LABEL")?,
            metrics_endpoint: spira_config::process::metrics_endpoint(),
            usage_roots: runtime::usage::Roots::live(&run_dir),
            unit_usage: Mutex::default(),
            overrides_dir: PathBuf::from(spira_config::process::cfg("SPIRA_OVERRIDES")?),
            calling: Box::new(ProcessCalling::new(run_dir.clone(), &lc_socket)),
            run_dir,
            units,
            proc: Arc::new(runtime::ports::SysProc),
            exec: Box::new(crate::exec::exec_program),
            overrides_held: Default::default(),
            dial: runtime_host::dial::Dial::configured(),
        })
    }

    pub fn units(&self) -> Result<&dyn Units, String> {
        self.units
            .as_deref()
            .ok_or("no unit manager configured".into())
    }

    /// What the watchers' reads are asked through: the store, the run directory, the wiki and the mail.
    pub fn world(&self) -> task_kernel::world::World {
        task_kernel::world::World {
            run_dir: self.run_dir.clone(),
            lc_socket: self.lc_socket.clone(),
            wiki: self.wiki.clone(),
            mail: self.mail.clone(),
            ask_label: self.ask_label.clone(),
            ..Default::default()
        }
    }

    /// What the flow reads are asked through: [`Env::world`] and the flow's own keys.
    pub fn flow_world(&self) -> Result<task_kernel::world::World, String> {
        use spira_config::process::cfg;
        fn optional<T: std::str::FromStr>(key: &str) -> Result<Option<T>, String> {
            let raw = cfg(key)?;
            match raw.trim() {
                "" => Ok(None),
                v => v
                    .parse()
                    .map(Some)
                    .map_err(|_| format!("{key} is not a valid value: {raw:?}")),
            }
        }
        Ok(task_kernel::world::World {
            metrics_endpoint: self.metrics_endpoint.clone(),
            scope_label: cfg("SPIRA_SCOPE_LABEL")?,
            velocity_floor: optional("SPIRA_FLOW_VELOCITY_FLOOR")?,
            dwell_limit: optional("SPIRA_FLOW_DWELL_LIMIT_SECS")?,
            export_bin: "tsd-lifecycle-export".into(),
            ..self.world()
        })
    }

    /// What the bead sweep's reads are asked through: [`Env::world`], the repository map and the queue.
    pub fn sweep_world(&self) -> Result<task_kernel::world::World, String> {
        use spira_config::process::cfg;
        Ok(task_kernel::world::World {
            repo_map: PathBuf::from(cfg("SPIRA_REPO_MAP")?),
            queue_dir: PathBuf::from(cfg("SPIRA_QUEUE_DIR")?),
            ..self.world()
        })
    }

    /// Where the sentinel's runners work: the run directory, the store and the unit manager.
    pub fn site(&self) -> crate::acts::Site<'_> {
        crate::acts::Site {
            run_dir: &self.run_dir,
            lc_socket: &self.lc_socket,
            units: self.units.as_deref(),
        }
    }

    pub fn place(&self) -> crate::persona_ops::Place<'_> {
        crate::persona_ops::Place {
            run_dir: &self.run_dir,
            lc_socket: &self.lc_socket,
            units: self.units.as_deref(),
        }
    }

    pub fn triggers(&self) -> crate::triggers::Place<'_> {
        crate::triggers::Place {
            run_dir: &self.run_dir,
            lc_socket: &self.lc_socket,
        }
    }
}
