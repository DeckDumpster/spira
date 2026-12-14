use std::path::Path;

use crate::Effects;

impl runtime_watchers::checks::wake_audit::HostBinding for Effects {
    fn task_reads_undeclared(&self) -> Result<String, String> {
        runtime_watchers::checks::wake_audit::task_reads_undeclared(
            &self.world.lc_socket,
            crate::tasks::all(),
        )
    }
}

impl runtime_watchers::checks::Host for Effects {
    fn run_dir(&self) -> &Path {
        &self.world.run_dir
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }
}
