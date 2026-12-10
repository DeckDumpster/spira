use std::path::{Path, PathBuf};
use std::sync::Arc;

use runtime::ports::Proc;
use spira_store::lc_call::LcClient;
use tasks_sweeps::{sweep_archive, sweep_reclaim};

use crate::{hel_reap, hel_sweep};

type Pins = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;
type Vars = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;
type Make<T> = Box<dyn Fn() -> Result<T, String> + Send + Sync>;

/// Everything a runner reaches outside itself through, so a test hands it fakes.
pub struct Env {
    pub run_dir: PathBuf,
    pub lc: LcClient,
    pub pins: Pins,
    pub vars: Vars,
    pub proc: Arc<dyn Proc>,
    pub units: Option<Arc<dyn runtime::units::Units>>,
    pub refs: spira_pub::refs::RefBus,
    pub metrics_endpoint: Option<String>,
    pub reap_world: Make<hel::real::Real>,
    pub archive_paths: Make<sweep_archive::archive::Paths>,
    pub repos: Box<dyn Fn() -> Vec<sweep_reclaim::Repo> + Send + Sync>,
}

impl Env {
    /// The environment of the process: its pinned config, its run directory's store socket, the
    /// registry and the unit manager the scheduler would have used.
    pub fn pinned(units: Option<Arc<dyn runtime::units::Units>>) -> Result<Env, String> {
        let run_dir = PathBuf::from(spira_config::process::cfg("SPIRA_RUN")?);
        let lc = LcClient::socket(PathBuf::from(spira_config::process::cfg(
            "SPIRA_LC_SOCKET",
        )?));
        let world = task_kernel::world::World {
            repo_map: PathBuf::from(spira_config::process::cfg("SPIRA_REPO_MAP")?),
            home_repo: spira_config::process::cfg("SPIRA_HOME_REPO")?,
            ..Default::default()
        };
        let reap_run = run_dir.clone();
        let reap_lc = lc.clone();
        Ok(Env {
            run_dir,
            lc,
            pins: Box::new(spira_config::process::cfg),
            vars: Box::new(|k| std::env::var(k).ok()),
            proc: Arc::new(runtime::ports::SysProc),
            units,
            refs: spira_pub::refs::RefBus::configured("worker-housekeeping"),
            metrics_endpoint: spira_config::process::metrics_endpoint(),
            reap_world: Box::new(move || {
                let run = reap_run.clone();
                hel_reap::world_with(
                    &run,
                    &spira_config::process::cfg("SPIRA_RELEASE")?,
                    &reap_lc,
                    |home| {
                        tasks_sentinel::held_inputs::held_registry(
                            &run,
                            "hel",
                            std::env::vars().collect(),
                            home,
                        )
                    },
                )
            }),
            archive_paths: Box::new(sweep_archive::archive_paths),
            repos: Box::new(move || sweep_reclaim::repos(&world)),
        })
    }

    pub fn pin(&self, key: &str) -> Result<String, String> {
        (self.pins)(key)
    }

    pub fn world(&self) -> Result<hel::real::Real, String> {
        (self.reap_world)()
    }

    /// The hel world `hel.sweep` acts through: the reap world with the pinned forge program.
    pub fn sweep_world(&self) -> Result<hel::real::Real, String> {
        let p = hel_sweep::Pinned::read(&*self.pins)?;
        Ok(self.world()?.with_gh(&p.gh, &p.gh_timeout))
    }

    pub fn run_dir(&self) -> &Path {
        &self.run_dir
    }
}
