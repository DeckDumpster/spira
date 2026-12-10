use std::path::Path;

use runtime_watchers::effects;

use crate::Effects;

impl runtime_watchers::checks::wake_audit::HostBinding for Effects {
    fn task_reads_undeclared(&self) -> Result<String, String> {
        runtime_watchers::checks::wake_audit::task_reads_undeclared(
            &self.world.lc_socket,
            crate::groups::all(),
        )
    }
}

impl runtime_watchers::checks::Host for Effects {
    fn run_dir(&self) -> &Path {
        &self.world.run_dir
    }

    fn ping(&self, spec: &runtime::EffectSpec) -> Result<String, String> {
        effects::ping(&self.heartbeat_url, spec)
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }
}
