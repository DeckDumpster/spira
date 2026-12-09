use std::path::Path;

use runtime_watchers::effects::{self, Standing};

use crate::{Effects, Settings};

impl runtime_watchers::Config for Settings {
    fn heartbeat_secs(&self) -> u64 {
        self.heartbeat_secs
    }

    fn ping_deadline_ms(&self) -> u64 {
        Settings::ping_deadline_ms(self)
    }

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
            bus: &self.bus,
            enabled: &self.enabled,
            reconciling: &self.reconciling,
        }
    }

    pub(crate) fn once(
        &self,
        key: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String> {
        self.standing().once(key, act)
    }

    pub(crate) fn say_review(&self, topic: &str, value: &serde_json::Value) -> Result<(), String> {
        runtime_watchers::review_topics::say(&|n| self.dial.publisher(n), topic, value)
    }
}
