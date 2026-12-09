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
}

impl Effects {
    pub(crate) fn gate_say(&self) -> landing_pass::gateq::Say {
        let dial = self.dial.clone();
        self.gate_say
            .get_or_init(|| landing_pass::gateq::say_on(move || dial.publisher("gate.worker")))
            .clone()
    }
}
