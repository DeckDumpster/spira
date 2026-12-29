use std::path::PathBuf;
use std::sync::Arc;

use crate::sentinel_call::{Calling, ProcessCalling};
use runtime::ports::Proc;
use runtime::units::{Backend, UnitChanges, Units};

/// Runs the work request `id` to its bound: its exit code and what it printed.
pub type Exec = Box<dyn Fn(&str, u64) -> (i32, String) + Send + Sync>;

/// Everything a runner reaches outside itself through, so a test hands it fakes.
pub struct Env {
    pub run_dir: PathBuf,
    pub lc_socket: PathBuf,
    pub overrides_dir: PathBuf,
    pub units: Option<Arc<dyn Units>>,
    /// The unit manager's signals; without them no answer over a live dwarf is held.
    pub unit_changes: Option<Arc<dyn UnitChanges>>,
    /// What the last full observe read, and what it waits on.
    pub observed: crate::sentinel_call::Observed,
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
    pub store: crate::unit_usage::Store,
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
    pub fn pinned(backend: Option<Backend>) -> Result<Env, String> {
        let units = backend.as_ref().map(Backend::units);
        let run_dir = PathBuf::from(spira_config::process::cfg("SPIRA_RUN")?);
        let lc_socket = PathBuf::from(spira_config::process::cfg("SPIRA_LC_SOCKET")?);
        // The config and the runes are read once per process: at its start, so the first
        // scheduler pass costs what the later ones do. A refusal here is the pass's to report.
        let _ = spira_config::process::config();
        if let Ok(home) = spira_config::resolve::locate_home_for_process() {
            spira_config::runes::spira_runes(&home, None);
        }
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
            store: crate::unit_usage::Store {
                unit: spira_config::process::cfg("SPIRA_DOLT_UNIT")?,
                target_mib: spira_config::process::cfg("SPIRA_DOLT_MEM_LIMIT_MIB")?
                    .parse()
                    .map_err(|e| format!("SPIRA_DOLT_MEM_LIMIT_MIB: {e}"))?,
            },
            overrides_dir: PathBuf::from(spira_config::process::cfg("SPIRA_OVERRIDES")?),
            calling: Box::new(ProcessCalling::new(run_dir.clone(), &lc_socket)),
            run_dir,
            units,
            unit_changes: backend.as_ref().and_then(Backend::changes),
            observed: Default::default(),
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
        Ok(task_kernel::world::World {
            metrics_endpoint: self.metrics_endpoint.clone(),
            scope_label: cfg("SPIRA_SCOPE_LABEL")?,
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
}
