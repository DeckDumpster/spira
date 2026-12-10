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
            mail: Some(self.reconciler_mail()),
            landrefs: &self.landrefs,
            memo: &self.memo,
            seams: &self.seams,
            bus: &self.bus,
            enabled: &self.enabled,
            reconciling: &self.reconciling,
        }
    }

    /// The reconciler's mail, sent as a request to the program that delivers mail.
    fn reconciler_mail(&self) -> runtime_watchers::reconcile_host::SendMail {
        let programs = self.programs.clone();
        std::sync::Arc::new(move |m| {
            let input = serde_json::to_string(m).map_err(|e| e.to_string())?;
            let spec = runtime::EffectSpec::keyed(
                runtime_watchers::reconcile_host::MAIL,
                &m.subject,
                input,
                runtime_watchers::reconcile_host::MAIL_DEADLINE_MS,
            );
            runtime_host::programs::ask(programs.as_deref(), &spec).map(|_| ())
        })
    }

    pub(crate) fn once(
        &self,
        key: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String> {
        self.standing().once(key, act)
    }

}
