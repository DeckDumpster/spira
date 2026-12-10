use std::path::PathBuf;
use std::sync::Arc;

use runtime::ports::Proc;
use runtime::units::Units;
use tasks_sentinel::sentinel_call::{Calling, ProcessCalling};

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
    pub overrides_held: runtime_watchers::wiki_git::Held,
}

impl Env {
    /// The environment of the process: its pinned config's run directory, store socket and
    /// overrides, and the unit manager the scheduler would have used.
    pub fn pinned(units: Option<Arc<dyn Units>>) -> Result<Env, String> {
        let run_dir = PathBuf::from(spira_config::process::cfg("SPIRA_RUN")?);
        Ok(Env {
            lc_socket: PathBuf::from(spira_config::process::cfg("SPIRA_LC_SOCKET")?),
            overrides_dir: PathBuf::from(spira_config::process::cfg("SPIRA_OVERRIDES")?),
            calling: Box::new(ProcessCalling(run_dir.clone())),
            run_dir,
            units,
            proc: Arc::new(runtime::ports::SysProc),
            exec: Box::new(crate::exec::exec_program),
            overrides_held: Default::default(),
        })
    }

    pub fn units(&self) -> Result<&dyn Units, String> {
        self.units
            .as_deref()
            .ok_or("no unit manager configured".into())
    }

    pub fn place(&self) -> tasks_intake::persona_ops::Place<'_> {
        tasks_intake::persona_ops::Place {
            run_dir: &self.run_dir,
            lc_socket: &self.lc_socket,
            units: self.units.as_deref(),
        }
    }
}
