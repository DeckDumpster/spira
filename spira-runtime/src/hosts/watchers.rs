use std::path::Path;

use runtime_watchers::effects::{self, Standing};

use crate::{Effects, Settings};

impl runtime_watchers::Config for Settings {
    fn sweep_secs(&self) -> u64 {
        self.host.sweep_secs
    }

    fn reconciler_backstop_secs(&self) -> u64 {
        self.reconciler_backstop_secs
    }

    fn watchers(&self) -> &runtime_watchers::config::WatcherConfigs {
        &self.watchers
    }
}

impl runtime_watchers::checks::wake_audit::HostBinding for Effects {
    fn task_reads_undeclared(&self) -> Result<String, String> {
        runtime_watchers::checks::wake_audit::task_reads_undeclared(
            &self.world.lc_socket,
            crate::groups::all(),
        )
    }
}

impl runtime_watchers::Host for Effects {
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

impl Effects {
    pub(crate) fn standing(&self) -> Standing<'_> {
        Standing {
            reconciler: &self.reconciler,
            row_host: &self.row_host,
            world: &self.world,
            forge: &self.forge,
            mail: &self.mail,
            landrefs: &self.landrefs,
            memo: &self.memo,
            seams: &self.seams,
            reconciling: &self.reconciling,
        }
    }
}
