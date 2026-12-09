//! Family C, sweeps: the rows and code live in `tasks_sweeps`; this is the service's instance of them.

pub use tasks_sweeps::*;

use super::Task;
use crate::{Effects, Settings};

pub static TASKS: &[Task] = Sweeps::<Settings, Effects>::TASKS;

impl Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn repos(&self) -> Vec<sweep_reclaim::Repo> {
        self.world.repos()
    }

    fn refs(&self) -> &spira_pub::refs::RefBus {
        &self.refs
    }

    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }

    fn metrics_endpoint(&self) -> Option<&str> {
        self.world.metrics_endpoint.as_deref()
    }

    fn held_registry(
        &self,
        run: &std::path::Path,
        home: &std::path::Path,
    ) -> spira_config::repos::Registry {
        crate::held_inputs::held_registry(run, "hel", std::env::vars().collect(), home)
    }
}

/// What the archive sweep delivers outside the process, and how the composition drives it.
pub fn archive_declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    use sweep_archive::archive;
    vec![Declared {
        delivers: Delivery::Metric(sweep_archive::WRITTEN),
        drive: |hosted, drive| {
            let dir = drive.settings.world.run_dir.join("composition-archive");
            let paths = archive::Paths {
                archive: dir.clone(),
                projects: dir.join("projects"),
                default_projects: dir.join("default"),
                extra: vec![],
                worktree_root: dir.join("worktree"),
            };
            std::fs::create_dir_all(paths.pending()).map_err(|e| e.to_string())?;
            std::fs::write(
                paths.pending().join("row.json"),
                r#"{"source":"composition"}"#,
            )
            .map_err(|e| e.to_string())?;
            sweep_archive::index(&paths, hosted.effects.world.metrics_endpoint.as_deref())
                .map(|_| ())
        },
    }]
}
