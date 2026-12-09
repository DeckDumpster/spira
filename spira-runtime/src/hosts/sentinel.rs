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
        crate::held_inputs::held_registry(run, "sentinel", std::env::vars().collect(), home)
    }

    fn unit(&self, spec: &runtime::event::EffectSpec) -> Result<String, String> {
        Effects::unit(self, spec)
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn reload_source(&self, source: &str) -> Result<String, String> {
        crate::sources::submission::reload(source)
    }
}

/// What the composition drives of `gate.worker`: a claim on a queued job, said on `gate/<repo>/<bead>`.
pub fn gate_worker_declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{run_with, Declared, Delivery};
    use tasks_sentinel::gate_worker;
    vec![Declared {
        delivers: Delivery::Topic {
            family: "gate/<repo>/<bead>",
            sample: "gate/probe/sp-probe",
        },
        drive: |hosted, drive| {
            let job =
                landing_pass::gateq::Job::new("probe", "spira/sp-probe", "sp-probe", "t1", false);
            landing_pass::gateq::GateQueue::new(&drive.settings.world.run_dir)
                .enqueue(&job)
                .map_err(|e| e.to_string())?;
            run_with(
                hosted,
                gate_worker::CLAIM,
                &gate_worker::SlotJob {
                    slot: 0,
                    job: gate_worker::task_job(&job),
                },
            )
        },
    }]
}

pub fn sentinel_call_declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{run_with, Declared, Delivery};
    use tasks_sentinel::sentinel_call;
    vec![Declared {
        delivers: Delivery::Row {
            family: "call",
            mark: "composition-call",
        },
        drive: |hosted, _| {
            run_with(
                hosted,
                sentinel_call::METRIC,
                &serde_json::json!({ "rune": "composition-call", "result": "ok" }),
            )
        },
    }]
}

pub fn sentinel_pass_declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{run_with, Declared, Delivery};
    use tasks_sentinel::sentinel_pass;
    vec![Declared {
        delivers: Delivery::Row {
            family: "sentinel-phase",
            mark: "composition-phase",
        },
        drive: |hosted, _| {
            run_with(
                hosted,
                sentinel_pass::PHASE_METRIC,
                &serde_json::json!({ "phase": "composition-phase", "secs": 1 }),
            )
        },
    }]
}
