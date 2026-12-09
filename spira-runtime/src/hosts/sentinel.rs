use crate::Effects;

impl tasks_sentinel::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn metrics_endpoint(&self) -> Option<&str> {
        self.world.metrics_endpoint.as_deref()
    }

    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }

    fn refs(&self) -> &spira_pub::refs::RefBus {
        &self.refs
    }

    fn say_stop(&self, said: (String, Option<serde_json::Value>)) {
        self.dial.say_stop(said)
    }

    fn vm_state_dir(&self) -> Option<&std::path::Path> {
        self.vm_pool.as_ref().map(|p| p.state_dir.as_path())
    }

    fn gate_say(&self) -> landing_pass::gateq::Say {
        Effects::gate_say(self)
    }

    fn tower(&self) -> &sentinel::tower::Carry {
        &self.tower
    }

    fn held_registry(
        &self,
        run: &std::path::Path,
        home: &std::path::Path,
    ) -> spira_config::repos::Registry {
        tasks_sentinel::held_inputs::held_registry(
            run,
            "sentinel",
            std::env::vars().collect(),
            home,
        )
    }

    fn unit(&self, spec: &runtime::event::EffectSpec) -> Result<String, String> {
        Effects::unit(self, spec)
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn reload_source(&self, source: &str) -> Result<String, String> {
        runtime_host::sources::submission::reload(source)
    }
}

impl Effects {
    pub(crate) fn gate_say(&self) -> landing_pass::gateq::Say {
        let dial = self.dial.clone();
        self.gate_say
            .get_or_init(|| landing_pass::gateq::say_on(move || dial.publisher("gate.worker")))
            .clone()
    }
}
