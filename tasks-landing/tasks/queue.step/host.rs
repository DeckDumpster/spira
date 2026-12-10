use std::path::PathBuf;

use crate::Effects;

impl tasks_landing::queue_step::Needs for Effects {
    fn batches_on_store(&self) -> bool {
        self.world.batches_on_store
    }

    fn start_unit(
        &self,
        task: &str,
        key: &str,
        argv: Vec<String>,
        vars: Vec<(String, String)>,
        cwd: Option<PathBuf>,
    ) -> Result<String, String> {
        tasks_batcher::batcher_local::edge::start_unit(
            self.units.as_deref(),
            task,
            key,
            argv,
            vars,
            cwd,
        )
    }
}
