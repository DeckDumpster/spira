use runtime::EffectSpec;

use crate::Effects;

impl tasks_cockpit::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn cockpit_view_dir(&self) -> &std::path::Path {
        &self.world.cockpit_view_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn snapshot_broker(&self) -> Option<std::path::PathBuf> {
        self.snapshot_broker.clone()
    }

    fn units(&self) -> Option<std::sync::Arc<dyn runtime::units::Units>> {
        self.units.clone()
    }

    fn vm_pool(&self) -> Option<std::sync::Arc<round_vm::pool::Pool>> {
        self.vm_pool.clone()
    }

    fn cockpit_send(&self, topic: &str, payload: &serde_json::Value) -> Result<(), String> {
        Effects::cockpit_send(self, topic, payload)
    }

    fn send_alert(&self, input: &str) -> Result<String, String> {
        tasks_alert::alert::send(self, input)
    }
}

impl Effects {
    /// Sends one retained snapshot topic; a broker that is down is handed it when it returns.
    pub(crate) fn cockpit_send(
        &self,
        topic: &str,
        payload: &serde_json::Value,
    ) -> Result<(), String> {
        let build = || {
            self.dial
                .publisher("cockpit-collect")
                .inspect_err(|e| eprintln!("cockpit: no snapshot will be published: {e}"))
                .ok()
                .map(runtime_host::resident_topics::ResidentTopics::new)
        };
        self.cockpit_topics
            .get_or_init(build)
            .as_ref()
            .ok_or("no broker is configured to publish the cockpit snapshot to")?
            .publish_one(topic, payload)
    }
}

impl Effects {
    /// One `unit.*` effect (`spec.name`) on the configured unit manager, through
    /// `runtime::units::effect`, so the host and the simulator answer it the same way.
    pub(crate) fn unit(&self, spec: &EffectSpec) -> Result<String, String> {
        let units = self.units.as_deref().ok_or("no unit manager configured")?;
        let done = runtime::units::effect(units, &spec.name, &spec.input)?;
        tasks_cockpit::cockpit::view::unit_effect(&spec.name, &spec.input);
        Ok(done)
    }
}
