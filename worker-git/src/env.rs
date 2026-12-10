use std::path::PathBuf;
use std::sync::Arc;

use runtime::ports::{Clock, Proc};
use spira_store::lc_call::LcClient;
use tasks_sentinel::gate_worker;

type Pins = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;
type RepoRoot = Box<dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync>;
type Hold = Box<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;
type Make<T> = Box<dyn Fn() -> Result<T, String> + Send + Sync>;

/// Everything a runner reaches outside itself through, so a test hands it fakes.
pub struct Env {
    pub run_dir: PathBuf,
    pub lc: LcClient,
    pub clock: Arc<dyn Clock>,
    pub proc: Arc<dyn Proc>,
    pub pins: Pins,
    pub units: Option<Arc<dyn runtime::units::Units>>,
    /// The VM pool's state directory, when the host has a pool.
    pub vm_state_dir: Option<PathBuf>,
    /// Where each move of a gate job is said.
    pub say: landing_pass::gateq::Say,
    pub repo_root: RepoRoot,
    pub hold: Hold,
    /// The VM pool's config, read again for each section read.
    pub vm_config: Make<round_vm::config::Config>,
}

impl Env {
    /// The environment of the process: its pinned config, its run directory's store socket, the
    /// VM pool and the unit manager the scheduler would have used, and the configured broker.
    pub fn pinned(
        clock: Arc<dyn Clock>,
        units: Option<Arc<dyn runtime::units::Units>>,
    ) -> Result<Env, String> {
        use spira_config::process::cfg;
        let run_dir = PathBuf::from(cfg("SPIRA_RUN")?);
        let lc = LcClient::socket(PathBuf::from(cfg("SPIRA_LC_SOCKET")?));
        let hold_lc = lc.within(std::time::Duration::from_secs(5));
        Ok(Env {
            run_dir,
            lc,
            clock,
            proc: Arc::new(runtime::ports::SysProc),
            pins: Box::new(cfg),
            units,
            vm_state_dir: round_vm::config::Config::load()
                .ok()
                .map(|c| round_vm::cli::pool_for(&c).state_dir),
            say: landing_pass::gateq::say_on(|| spira_pub::Publisher::new(gate_worker::NAME)),
            repo_root: Box::new(|repo| {
                let home = spira_config::resolve::locate_home_for_process()?;
                Ok(
                    spira_config::repos::Registry::from_env(std::env::vars().collect(), &home)
                        .root(repo),
                )
            }),
            hold: Box::new(move |bead, why| {
                let r = hold_lc
                    .call(&["hold", bead, "wait", why, gate_worker::NAME])
                    .map_err(|e| e.to_string())?;
                if r.code == 0 {
                    Ok(())
                } else {
                    Err(format!("spira-lc hold exited {}: {}", r.code, r.why()))
                }
            }),
            vm_config: Box::new(round_vm::config::Config::load),
        })
    }

    /// The gate worker's ports, read at this request's time.
    pub fn gate(&self) -> gate_worker::Ports<'_> {
        gate_worker::Ports {
            run_dir: &self.run_dir,
            say: self.say.clone(),
            pins: &*self.pins,
            units: self.units.as_deref(),
            vm_state_dir: self.vm_state_dir.as_deref(),
            now_ms: self.clock.now_ms(),
            proc: &*self.proc,
            repo_root: &*self.repo_root,
            hold: &*self.hold,
        }
    }
}
